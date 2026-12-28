#[cfg(feature = "host-pg")]
pub mod tail;
use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct RangeDimension {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) dimension: *mut sift_abi::PgNode,
    pub(crate) variable: *mut sift_abi::PgNode,
    pub(crate) found: u64,
}
impl RangeDimension {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [dm, rn] = [a.dimension, a.variable];
        let rk = fd_get(dm, FD_RELOPTINFO_RTEKIND);
        let sr = fd_ptr(dm, FD_RELOPTINFO_SUBROOT);
        let bri = fd_ptr(dm, FD_RELOPTINFO_BASERESTRICTINFO);
        let rn_no = fd_get(rn, FD_VAR_VARNO);
        let rn_att = fd_get(rn, FD_VAR_VARATTNO);
        if rk == 1 && !sr.is_null() {
            let q = read::planner_parse(sr).cast::<c_void>();
            let ha = fd_get(q.cast_const().cast(), FD_QUERY_HASAGGS);
            let hwf = fd_get(q.cast_const().cast(), FD_QUERY_HASWINDOWFUNCS);
            let hts = fd_get(q.cast_const().cast(), FD_QUERY_HASTARGETSRFS);
            let so = fd_ptr(q.cast_const().cast(), FD_QUERY_SETOPERATIONS);
            let lc = fd_get(q.cast_const().cast(), FD_QUERY_LIMITCOUNT);
            let jt = fd_ptr(q.cast_const().cast(), FD_QUERY_JOINTREE);
            let tl = fd_ptr(q.cast_const().cast(), FD_QUERY_TARGETLIST);
            let rt = fd_ptr(q.cast_const().cast(), FD_QUERY_RTABLE);
            if ha == 0
                && hwf == 0
                && hts == 0
                && so.is_null()
                && lc == 0
                && !jt.is_null()
                && fd_ptr(jt, FD_FROMEXPR_QUALS).is_null()
                && crate::plan::host::client::list_length(
                    field_pointer(jt, FD_FROMEXPR_FROMLIST).cast(),
                ) == 1
            {
                let mut te = ptr::null_mut();
                for i in 0..list_length(tl.cast()) as i64 {
                    let t = list_node(tl.cast(), i);
                    if read::tle_resno(t) == rn_att && read::tle_resjunk(t) == 0 {
                        te = t;
                    }
                }
                if !te.is_null() {
                    let (_, tg, _, _, v) = node_tags(
                        read::tle_expr(te).cast::<c_void>().cast_const().cast(),
                        true,
                    );
                    if tg == 6 && read::var_levelsup(v) == 0 {
                        let vn = fd_get(v, FD_VAR_VARNO);
                        let va = fd_get(v, FD_VAR_VARATTNO);
                        let rte = list_node(rt.cast(), vn as i64 - 1);
                        let mut ls = ptr::null_mut::<sift_abi::PgNode>();
                        if invoke::bool_ptr_ptr_int_bool_ptr(
                            sift_agg_range_join_list_vals as *mut sift_abi::PgNode,
                            sr,
                            rte.cast(),
                            va,
                            1,
                            (&raw mut ls).cast(),
                        )? != 0
                        {
                            *a = Self {
                                root: ls.cast(),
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
            for i in 0..list_length(bri.cast()) as i64 {
                let cl = field_pointer(list_node(bri.cast(), i).cast(), FD_RESTRICTINFO_CLAUSE);
                let tg = node_tags(cl, false).1;
                if tg == 9 {
                    let args = fd_ptr(cl, FD_OPEXPR_ARGS);
                    let on = fd_get(cl, FD_OPEXPR_OPNO);
                    let fnid = fd_get(cl, FD_OPEXPR_OPFUNCID);
                    if list_length(args.cast()) == 2 {
                        let na = list_node(args.cast(), 0).cast();
                        let nb = list_node(args.cast(), 1).cast();
                        let (_, mut vt, _, _, mut v) = node_tags(na, true);
                        let mut c = if node_tags(nb, false).1 == 7 {
                            nb
                        } else {
                            ptr::null_mut()
                        };
                        let oa = pg::operator_info(on)?;
                        let eq = oa.restriction == 101; // F_EQSEL == 101
                        let mut sb = fnid == 3861;
                        if (vt != 6 || read::var_levelsup(v) != 0) && node_tags(na, false).1 == 7 {
                            let (_, vt2, _, _, v2) = node_tags(nb, true);
                            vt = vt2;
                            v = v2;
                            c = na;
                            sb = fnid == 3859;
                        }
                        if vt == 6
                            && read::var_levelsup(v) == 0
                            && !c.is_null()
                            && read::var_no(v) == rn_no
                            && read::var_attno(v) == rn_att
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
                    let args = fd_ptr(cl, FD_SCALARARRAYOPEXPR_ARGS);
                    let on = fd_get(cl, FD_SCALARARRAYOPEXPR_OPNO);
                    let uo = fd_get(cl, FD_SCALARARRAYOPEXPR_USEOR);
                    if uo != 0 && list_length(args.cast()) == 2 {
                        let (_, vt, _, _, v) = node_tags(list_node(args.cast(), 0).cast(), true);
                        let ar = list_node(args.cast(), 1).cast();
                        let oa = pg::operator_info(on)?;
                        if vt == 6
                            && read::var_levelsup(v) == 0
                            && read::var_no(v) == rn_no
                            && read::var_attno(v) == rn_att
                            && oa.restriction == 101
                            && node_tags(ar, false).1 == 7
                            && read::const_isnull(ar) == 0
                        {
                            let aa = pg::array_info(read::const_value(ar))?;
                            let et = aa.element;
                            let ti = pg::type_layout(et as u32)?;
                            let da = pg::array_values(
                                aa.array,
                                et,
                                ti.len,
                                ti.byval as i64,
                                ti.align as i64,
                            )?;
                            let mut ls = ptr::null_mut::<sift_abi::PgNode>();
                            for j in 0..da.count as usize {
                                if unsafe { *da.nulls.cast::<bool>().add(j) } {
                                    continue;
                                }
                                let val = unsafe { *da.values.cast::<u64>().add(j) };
                                let c = pg::make_const(et, -1, 0, ti.len, val, 0, ti.byval)?;
                                ls = pg::append(ls.cast(), c)?.cast();
                            }
                            *a = Self {
                                root: ls.cast(),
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
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) variable: *mut sift_abi::PgNode,
    pub(crate) matches: u64,
}
impl RangeVar {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let rn_no = fd_get(a.variable, FD_VAR_VARNO);
        let rn_att = fd_get(a.variable, FD_VAR_VARATTNO);
        let ecs = field_pointer(a.root, FD_PLANNERINFO_EQ_CLASSES);
        for i in 0..list_length(ecs.cast()) as i64 {
            let ec = list_node(ecs.cast(), i).cast();
            let hc = fd_get(ec, FD_EQUIVALENCECLASS_EC_HAS_CONST);
            let br = fd_get(ec, FD_EQUIVALENCECLASS_EC_BROKEN);
            let ms = fd_ptr(ec, FD_EQUIVALENCECLASS_EC_MEMBERS);
            if hc == 0 || br != 0 {
                continue;
            }
            let (mut hr, mut c) = (false, ptr::null_mut());
            for j in 0..list_length(ms.cast()) as i64 {
                let em = list_node(ms.cast(), j).cast();
                let ex = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR);
                let ic = fd_get(em, FD_EQUIVALENCEMEMBER_EM_IS_CONST);
                let (_, vt, _, _, v) = node_tags(ex, true);
                if vt == 6
                    && read::var_levelsup(v) == 0
                    && read::var_no(v) == rn_no
                    && read::var_attno(v) == rn_att
                {
                    hr = true;
                } else if ic != 0 && node_tags(ex, false).1 == 7 {
                    c = ex;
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
fn constant_list(value: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if read::const_isnull(value) != 0 {
        Ok(ptr::null_mut())
    } else {
        pg::list1(value)
    }
}
