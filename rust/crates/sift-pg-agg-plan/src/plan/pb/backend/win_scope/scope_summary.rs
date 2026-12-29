use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::copy_string;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct CloseScope {
    pub(crate) plan: *mut sift_abi::PgNode,
}
impl CloseScope {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let sum = fd_ptr(sp, FD_SCOPEPLAN_SUMMARY);
        let irel = fd_ptr(sp, FD_SCOPEPLAN_IREL);
        if !sum.is_null() {
            pg::index_close(sum, sift_pg_base::pg::LockMode::NO_LOCK)?;
        }
        pg::relation_close(irel, sift_pg_base::pg::LockMode::NO_LOCK)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct FinishSummary {
    pub(crate) count: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
}
impl FinishSummary {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let sum = fd_ptr(sp, FD_SCOPEPLAN_SUMMARY);
        let irel = fd_ptr(sp, FD_SCOPEPLAN_IREL);
        a.count = if !sum.is_null() {
            1
        } else {
            bridge::tail::scope_count(sp, irel)?
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MarkerFlags {
    pub(crate) clause: *mut sift_abi::PgNode,
    pub(crate) marker: u64,
    pub(crate) inside: u64,
}
impl MarkerFlags {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let mut st = SiftStatus::Ok;
        let mut eb = SiftErrBuf::default();
        let hm = unsafe { holds_marker_walk(a.clause.cast(), ptr::null_mut(), &mut st, &mut eb) };
        let im = is_marker(a.clause)?;
        *a = Self {
            marker: u64::from(hm),
            inside: u64::from(im),
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MarkerNote {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) reason: *mut sift_abi::PgNode,
}
impl MarkerNote {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp_addr = fd_addr(a.plan, FD_AGGPLAN_SPEC);
        let mut mk = field_pointer(sp_addr, FD_SIFTAGGSPEC_MARKER);
        if mk.is_null() {
            mk = pg::alloc_zero(64)?;
            fd_set(mk, FD_SIFTAGGMARKER_ORD, (-1i64) as u64);
            fd_set_ptr(sp_addr, FD_SIFTAGGSPEC_MARKER, mk);
        }
        if fd_ptr(mk, FD_SIFTAGGMARKER_WHY).is_null() {
            fd_set_ptr(mk, FD_SIFTAGGMARKER_WHY, a.reason);
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MarkerKeys {
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) filter: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
    pub(crate) count: u64,
}
impl MarkerKeys {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [p, f] = [a.plan, a.filter];
        let ix = fd_ptr(p, FD_AGGPLAN_INDEX);
        let inf = fd_get(p, FD_AGGPLAN_IN_FILTER);
        let ops = fd_ptr(p, FD_AGGPLAN_OPS);
        let rl = fd_ptr(p, FD_AGGPLAN_REL);
        let rt = fd_ptr(p, FD_AGGPLAN_ROOT);
        let relid = fd_get(p, FD_AGGPLAN_RELID);
        let rta = pg::planner_rte(rt.cast(), read::relopt_relid(rl))?;
        let rs = !ix.is_null()
            && inf == 0
            && !ops.is_null()
            && !fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE).is_null()
            && fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0
            && (fd_get(rta.cast_const().cast(), FD_RANGETBLENTRY_RELKIND) as u8) == b'r';
        let sp_addr = fd_addr(p, FD_AGGPLAN_SPEC);
        let mk = field_pointer(sp_addr, FD_SIFTAGGSPEC_MARKER);
        let err_msg = |msg: &'static core::ffi::CStr| Self {
            plan: msg.as_ptr().cast_mut().cast(),
            ..Default::default()
        };
        if !rs {
            *a = err_msg(c"the scan reads no scope");
            return Ok(());
        }
        if a.count == 0 {
            *a = err_msg(c"scope qual inside another expression");
            return Ok(());
        }
        if !mk.is_null() && (fd_get(mk, FD_SIFTAGGMARKER_ORD) as i64) >= 0 {
            if fd_ptr(mk, FD_SIFTAGGMARKER_LEFT).is_null() {
                fd_set_ptr(
                    mk,
                    FD_SIFTAGGMARKER_LEFT,
                    c"second scope qual: a scan reads one scope"
                        .as_ptr()
                        .cast_mut()
                        .cast::<c_void>(),
                );
            }
            *a = Default::default();
            return Ok(());
        }
        let fargs = read::func_args(f).cast::<c_void>();
        let nth_s = |i| pg::ast_strip_relabel(list_node(fargs.cast(), i).cast());
        let (a0, a1, v, a3) = (nth_s(0), nth_s(1), nth_s(2), nth_s(3));
        let is_c = |n: *mut sift_abi::PgNode| {
            !n.is_null() && node_tags(n, false).1 == 7 && read::const_isnull(n) == 0
        };
        if !is_c(a0) || !is_c(a1) || !is_c(a3) {
            *a = err_msg(c"scope index, name or keys are not constants");
            return Ok(());
        }
        if (read::const_value(a0) & 0xFFFF_FFFF) != relid {
            *a = err_msg(c"scope index is not the scanned index");
            return Ok(());
        }
        if read::const_type(a3) == 1016 {
            let aa = pg::array_info(read::const_value(a3))?;
            if aa.has_nulls != 0 {
                *a = err_msg(c"a scope key is NULL");
                return Ok(());
            }
        }
        let mut col = 0i64;
        if !v.is_null()
            && node_tags(v, false).1 == 6
            && read::var_no(v) == read::relopt_relid(rl)
            && read::var_levelsup(v) == 0
        {
            let vatt = read::var_attno(v) as i64;
            let nc = fd_get(ix, FD_INDEXOPTINFO_NCOLUMNS);
            let ik = fd_ptr(ix, FD_INDEXOPTINFO_INDEXKEYS);
            for i in 0..nc as i64 {
                if arr_rw(ik, 4, i as u64, false, 1) as i64 == vatt {
                    col = i + 1;
                    break;
                }
            }
        }
        if col == 0 {
            *a = err_msg(c"member key is not a column of the scanned index");
            return Ok(());
        }
        let io_a = pg::index_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
        let ir = io_a;
        let sc_ops = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
        let mut ord = -1i64;
        if invoke::bool_ptr(field_pointer(sc_ops, FD_SIFTSCOPEOPS_READABLE), ir)? == 0 {
            ord = -2;
        } else {
            let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, ir)?;
            let ta = pg::text_cstring(read::const_value(a1))?;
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
                let sn = fd_ptr(s_o, FD_SIFTSCOPESPEC_KEY_NAME);
                if !sn.is_null() && unsafe { CStr::from_ptr(sn.cast()) }.to_bytes() == kn {
                    let ly =
                        pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTSCOPELAYOUT))?;
                    if invoke::scope_layout(sc_ops, ir, o as u64, ly)? != 0
                        && fd_get(ly, FD_SIFTSCOPELAYOUT_MEMBER_COL) as i64 == col
                    {
                        ord = o;
                    }
                    let _ = pg::free(ly)?;
                    break;
                }
            }
        }
        pg::index_close(ir, sift_pg_base::pg::LockMode::NO_LOCK)?;
        if ord < 0 {
            *a = err_msg(if ord == -2 {
                c"the scope summary of the index is not current"
            } else {
                c"no scope of that name is declared on the member key"
            });
        } else {
            let m = if mk.is_null() {
                let nm = pg::alloc_zero(crate::plan::host::client::struct_size(SZ_SIFTAGGMARKER))?;
                fd_set_ptr(sp_addr, FD_SIFTAGGSPEC_MARKER, nm);
                nm
            } else {
                mk
            };
            let ks_cp = pg::ast_copy(a3)?;
            fd_set(m, FD_SIFTAGGMARKER_ORD, ord as u64);
            fd_set(m, FD_SIFTAGGMARKER_MEMBER_COL, col as u64);
            fd_set_ptr(m, FD_SIFTAGGMARKER_KEYS, ks_cp);
            a.flags = 1;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MarkerOrder {
    pub(crate) marker: *mut sift_abi::PgNode,
}
impl MarkerOrder {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ord = fd_get(a.marker, FD_SIFTAGGMARKER_ORD);
        let mc = fd_get(a.marker, FD_SIFTAGGMARKER_MEMBER_COL);
        let ks = fd_ptr(a.marker, FD_SIFTAGGMARKER_KEYS);
        let why = fd_ptr(a.marker, FD_SIFTAGGMARKER_WHY);
        let left = fd_ptr(a.marker, FD_SIFTAGGMARKER_LEFT);
        let l0 = pg::int_list(ord as i64)?;
        let l0 = pg::append_int(l0, mc as i64)?;
        let mk_s1 = |p: *mut sift_abi::PgNode| -> Result<*mut sift_abi::PgNode, SiftError> {
            if p.is_null() {
                return Ok(ptr::null_mut());
            }
            let s = pg::make_string(p, 1)?;
            pg::list1(s)
        };
        a.marker = pg::list5(l0, ks, mk_s1(why)?, mk_s1(left)?, core::ptr::null_mut())?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct NewMarker {
    pub(crate) list: *mut sift_abi::PgList,
}
impl NewMarker {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let l = a.list;
        let m = pg::alloc_zero(64)?;
        let l0 = list_node(l, 0);
        let s_of = |idx: i64| -> *mut sift_abi::PgNode {
            let sub = list_node(l, idx);
            if sub.is_null() {
                return core::ptr::null_mut();
            }
            inspect::string_value(list_node(sub.cast(), 0).cast())
        };
        fd_set(
            m,
            FD_SIFTAGGMARKER_ORD,
            crate::plan::host::client::list_int(l0.cast(), 0),
        );
        fd_set(
            m,
            FD_SIFTAGGMARKER_MEMBER_COL,
            crate::plan::host::client::list_int(l0.cast(), 1),
        );
        fd_set_ptr(m, FD_SIFTAGGMARKER_KEYS, list_ptr(l, 1).cast::<c_void>());
        fd_set_ptr(m, FD_SIFTAGGMARKER_WHY, s_of(2));
        fd_set_ptr(m, FD_SIFTAGGMARKER_LEFT, s_of(3));
        a.list = m.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct BindMarker {
    pub(crate) flags: i64,
    pub(crate) state: *mut sift_abi::PgNode,
    pub(crate) estate: *mut sift_abi::PgExecutorState,
}
impl BindMarker {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        bridge::tail::bind_marker(a.state, a.estate, a.flags)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ExplainScopeMarker {
    pub(crate) marker: *mut sift_abi::PgNode,
    pub(crate) explain: *mut sift_abi::PgExplainState,
    pub(crate) index: u64,
}
impl ExplainScopeMarker {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [m, es] = [a.marker, a.explain.cast()];
        if m.is_null() {
            return Ok(());
        }
        let ord = fd_get(m, FD_SIFTAGGMARKER_ORD);
        let ks = fd_ptr(m, FD_SIFTAGGMARKER_KEYS);
        let qual = fd_ptr(m, FD_SIFTAGGMARKER_QUAL);
        let mems = fd_get(m, FD_SIFTAGGMARKER_MEMBERS);
        let us = fd_get(m, FD_SIFTAGGMARKER_UNITS_SKIPPED);
        let why = fd_ptr(m, FD_SIFTAGGMARKER_WHY);
        let left = fd_ptr(m, FD_SIFTAGGMARKER_LEFT);
        let exp_txt =
            |k: &'static core::ffi::CStr, v: *mut sift_abi::PgNode| -> Result<(), SiftError> {
                pg::explain_text(es, k.as_ptr().cast_mut().cast(), v)
            };
        let exp_int = |k: &'static core::ffi::CStr, v: i64| -> Result<(), SiftError> {
            pg::explain_integer(es, k.as_ptr().cast_mut().cast(), v)
        };
        if (ord as i64) >= 0 {
            let io_a = pg::index_open(a.index, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            let ix = io_a;
            let mut rn = crate::plan::host::operations::ApScopeCatalog {
                action: 6,
                kind: 5,
                flags: 27,
                object: ix.cast(),
                ..Default::default()
            };
            operations::scope_catalog(&mut rn)?;
            let ss = invoke::ptr_ptr(sift_scope_specs as *mut sift_abi::PgNode, ix)?;
            let s_o = u2p(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, ord, false, 0));
            let rns = unsafe { CStr::from_ptr(u2p(rn.action).cast()) }
                .to_str()
                .unwrap_or("");
            let kns =
                unsafe { CStr::from_ptr(field_pointer(s_o, FD_SIFTSCOPESPEC_KEY_NAME).cast()) }
                    .to_str()
                    .unwrap_or("");
            let msg = format!("{rns} ({kns})\0");
            let mp = copy_string(msg.as_ptr().cast_mut().cast())?;
            exp_txt(c"Scope Index", mp)?;
            pg::index_close(ix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            let ck =
                invoke::int_ptr(sift_agg_scope_const_keys as *mut sift_abi::PgNode, ks)? as i64;
            exp_int(c"Scope Key Count", ck)?;
            exp_txt(
                c"Scope Row Matching",
                c"Once per member".as_ptr().cast_mut().cast(),
            )?;
            if fd_get(es, FD_EXPLAINSTATE_ANALYZE) != 0 && !qual.is_null() {
                exp_int(c"Scope Members", mems as i64)?;
                exp_int(c"Scope Storage Units Skipped", us as i64)?;
            }
        }
        if (ord as i64) < 0 && !why.is_null() {
            exp_txt(c"Scope Fallback", why)?;
        }
        if !left.is_null() {
            exp_txt(c"Remaining Scope Filter", left)?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MemberColumn {
    pub(crate) column: i64,
    pub(crate) index: i64,
    pub(crate) plan: *mut sift_abi::PgNode,
    pub(crate) expression: *mut sift_abi::PgNode,
    pub(crate) found: u64,
}
impl MemberColumn {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        let br = pg::ast_strip_relabel(a.expression);
        let is_v = !br.is_null() && node_tags(br, false).1 == 6;
        let ic = if is_v {
            invoke::int_ptr_ptr(sift_agg_scope_index_col as *mut sift_abi::PgNode, sp, br)? as i64
        } else {
            0
        };
        let pc = invoke::int_ptr_ptr(
            sift_agg_scope_period_col as *mut sift_abi::PgNode,
            sp,
            a.expression,
        )? as i64;
        *a = Self {
            found: u64::from(is_v),
            column: ic,
            index: pc,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct MemberRollup {
    pub(crate) plan: *mut sift_abi::PgNode,
}
impl MemberRollup {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = a.plan;
        fd_set(sp, FD_SCOPEPLAN_SPEC_MEMBER_ROLLUP, 1);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct IndexLegs {
    pub(crate) count: i64,
    pub(crate) legs: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
    pub(crate) oid: u64,
}
impl IndexLegs {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let io_a = pg::index_open(a.oid, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        let buf = pg::alloc(192 * 8)?;
        let mut cnt = 0i64;
        let has_ss = collect_legs_buf(io_a, buf.cast(), &mut cnt)?;
        pg::index_close(io_a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        *a = Self {
            legs: buf,
            valid: u64::from(has_ss),
            count: cnt,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct HasSubclass {
    pub(crate) found: u64,
    pub(crate) oid: u64,
}
impl HasSubclass {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ap = pg::has_subclass(a.oid)?;
        a.found = ap;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinEquivalence {
    pub(crate) first: i64,
    pub(crate) second: i64,
    pub(crate) count: i64,
    pub(crate) root: *mut sift_abi::PgNode,
}
impl JoinEquivalence {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let rt = a.root;
        a.root = ptr::null_mut();
        let ecs = field_pointer(rt, FD_PLANNERINFO_EQ_CLASSES);
        let s2 = pg::bms_singleton(a.count)?;
        for i in 0..list_length(ecs.cast()) as i64 {
            let ms = field_pointer(list_node(ecs.cast(), i), FD_EQUIVALENCECLASS_EC_MEMBERS);
            let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
            for j in 0..list_length(ms.cast()) as i64 {
                let em = list_node(ms.cast(), j).cast();
                let ex = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_EXPR);
                let er = fd_ptr(em, FD_EQUIVALENCEMEMBER_EM_RELIDS);
                let v = pg::ast_strip_relabel(ex);
                if node_tags(v, false).1 == 6
                    && read::var_no(v) == a.second as u64
                    && read::var_attno(v) as i64 == a.first
                {
                    ky = ex;
                } else if crate::plan::host::client::bitmap(er.cast())
                    .equals(crate::plan::host::client::bitmap(s2.cast()))
                    && node_tags(v, false).1 != 6
                {
                    ot = ex;
                }
            }
            if !ky.is_null() && !ot.is_null() {
                let dk = invoke::ptr_ptr_ptr_bool(
                    sift_agg_deparse_planning as *mut sift_abi::PgNode,
                    rt,
                    ky,
                    1,
                )?;
                let do_ = invoke::ptr_ptr_ptr_bool(
                    sift_agg_deparse_planning as *mut sift_abi::PgNode,
                    rt,
                    ot,
                    1,
                )?;
                let s1 = unsafe { CStr::from_ptr(dk.cast()) }.to_str().unwrap_or("");
                let s2s = unsafe { CStr::from_ptr(do_.cast()) }.to_str().unwrap_or("");
                let msg = format!("({s1} = {s2s})\0");
                a.root = copy_string(msg.as_ptr().cast_mut().cast())?;
                return Ok(());
            }
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinList {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) aliases: *mut sift_abi::PgBitmapset,
}
impl JoinList {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ji = fd_ptr(a.root, FD_PLANNERINFO_JOIN_INFO_LIST);
        let ab = fd_ptr(a.root, FD_PLANNERINFO_ALL_BASERELS);
        *a = Self {
            root: ji,
            aliases: ab.cast(),
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinKind {
    pub(crate) relation: *mut sift_abi::PgBitmapset,
    pub(crate) kind: u64,
}
impl JoinKind {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sr = fd_ptr(a.relation.cast(), FD_SPECIALJOININFO_SYN_RIGHTHAND);
        let jt = fd_get(a.relation.cast(), FD_SPECIALJOININFO_JOINTYPE);
        *a = Self {
            relation: sr.cast(),
            kind: jt,
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct JoinKeys {
    pub(crate) count: i64,
    pub(crate) index: i64,
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl JoinKeys {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ecs = field_pointer(a.root, FD_PLANNERINFO_EQ_CLASSES);
        for i in 0..list_length(ecs.cast()) as i64 {
            let ec = list_node(ecs.cast(), i);
            let hc = fd_get(ec.cast(), FD_EQUIVALENCECLASS_EC_HAS_CONST);
            let hv = fd_get(ec.cast(), FD_EQUIVALENCECLASS_EC_HAS_VOLATILE);
            let ms = fd_ptr(ec.cast(), FD_EQUIVALENCECLASS_EC_MEMBERS);
            if hc != 0 || hv != 0 {
                continue;
            }
            let (mut ky, mut ot) = (false, false);
            for j in 0..list_length(ms.cast()) as i64 {
                let v = pg::ast_strip_relabel(field_pointer(
                    list_node(ms.cast(), j).cast(),
                    FD_EQUIVALENCEMEMBER_EM_EXPR,
                ));
                if node_tags(v, false).1 == 6 && read::var_levelsup(v) == 0 {
                    let vn = fd_get(v, FD_VAR_VARNO);
                    let va = fd_get(v, FD_VAR_VARATTNO);
                    ky |= vn == a.index as u64 && va as i64 == a.count;
                    ot |= vn != a.index as u64;
                }
            }
            if ky && ot {
                a.flags = 1;
                return Ok(());
            }
        }
        a.flags = 0;
        Ok(())
    }
}
