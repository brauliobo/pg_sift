use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::new_node;
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
#[derive(Default)]
pub(crate) struct Periods {
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) keys: *mut sift_abi::PgNode,
    pub(crate) extra: *mut sift_abi::PgNode,
}
impl Periods {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let s = a.spec;
        let mut ex = ptr::null_mut();
        if !a.extra.is_null() {
            let ntd = fd_get(s, FD_SCOPESPEC_NTOPK_DIMS);
            let lc = fd_get(s, FD_SCOPESPEC_LIST_CUBE);
            let nbb = fd_get(s, FD_SCOPESPEC_NBIN_BANDS);
            let tde = fd_ptr(s, FD_SCOPESPEC_TOPK_DIM_EXPRS);
            let msv = fd_ptr(s, FD_SCOPESPEC_MAP_SLOT_VALS);
            let bbv = fd_ptr(s, FD_SCOPESPEC_BIN_BAND_VALS);
            let lfv = fd_ptr(s, FD_SCOPESPEC_LC_FILTER_VALS);
            let mut qs = ptr::null_mut();
            for k in 0..ntd as i64 {
                qs = pg::append(
                    qs,
                    field_pointer(bridge::topk_dimension(s, k), FD_SCOPETOPKDIM_QUALS),
                )?;
            }
            let items = if lc != 0 || (nbb as i64) > 0 {
                pg::list5(a.extra, qs, tde, msv, bbv)?
            } else {
                pg::list4(a.extra, qs, tde, msv)?
            };
            ex = if lc != 0 {
                pg::append(items, lfv)?
            } else {
                items
            };
        }
        let mm = fd_ptr(s, FD_SCOPESPEC_MAP_MEAS);
        let pl = fd_ptr(s, FD_SCOPESPEC_PERIOD_LABELS);
        let dp = invoke::ptr_ptr(sift_agg_scope_dim_pack as *mut sift_abi::PgNode, s)?;
        a.spec = pg::list5(a.keys, mm, dp, pl, ex)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct NewSpec {
    pub(crate) keys: *mut sift_abi::PgList,
}
impl NewSpec {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let pk = a.keys;
        let sp = pg::alloc_zero(672)?;
        fd_set_ptr(sp, FD_SCOPESPEC_MAP_MEAS, list_ptr(pk, 1).cast::<c_void>());
        fd_set_ptr(
            sp,
            FD_SCOPESPEC_PERIOD_LABELS,
            list_ptr(pk, 3).cast::<c_void>(),
        );
        let d = if list_length(pk) >= 3 {
            list_ptr(pk, 2).cast::<c_void>()
        } else {
            core::ptr::null_mut()
        };
        invoke::void_ptr_ptr(
            sift_agg_scope_dim_unpack as *mut sift_abi::PgNode,
            d.cast(),
            sp,
        )?;
        a.keys = sp.cast();
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct SetPeriods {
    pub(crate) count: i64,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) extra: *mut sift_abi::PgNode,
}
impl SetPeriods {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [s, ex] = [a.spec, a.extra];
        let n = list_length(ex.cast());
        fd_set_ptr(
            s,
            FD_SCOPESPEC_TOPK_DIM_EXPRS,
            list_ptr(ex.cast(), 2).cast::<c_void>(),
        );
        let optional = [
            (3, FD_SCOPESPEC_MAP_SLOT_VALS),
            (4, FD_SCOPESPEC_BIN_BAND_VALS),
            (5, FD_SCOPESPEC_LC_FILTER_VALS),
        ];
        for (index, field) in optional {
            let values = if n > index {
                list_ptr(ex.cast(), index as i64).cast::<c_void>()
            } else {
                core::ptr::null_mut()
            };
            fd_set_ptr(s, field, values);
        }
        a.count = fd_get(s, FD_SCOPESPEC_NPERIODS) as i64;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct WindowDimensionQuals {
    pub(crate) count: i64,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) quals: *mut sift_abi::PgNode,
}
impl WindowDimensionQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        for k in 0..a.count {
            fd_set_ptr(
                bridge::topk_dimension(a.spec, k),
                FD_SCOPETOPKDIM_QUALS,
                list_ptr(a.quals.cast(), k).cast::<c_void>(),
            );
        }
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct FindIndexes {
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) first_am: u64,
    pub(crate) second_am: u64,
}
impl FindIndexes {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let il = pg::relation_indexes(a.relation)?;
        let mut ixs = ptr::null_mut();
        for i in 0..list_length(il.cast()) as i64 {
            let ix = crate::plan::host::client::list_oid(il.cast(), i);
            let am = pg::relation_am(ix)?;
            if am == a.first_am || am == a.second_am {
                let sy = pg::lookup_index(ix, 0)?;
                if sy.found != 0 && (sy.flags & 12) == 12 {
                    ixs = pg::append_oid(ixs, ix)?;
                }
            }
        }
        a.relation = ixs;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct CompareType {
    pub(crate) strategy: i64,
    pub(crate) operator: u64,
    pub(crate) type_id: u64,
}
impl CompareType {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let tc = pg::type_cache(a.type_id, 0x200)?;
        a.strategy = if tc.btree_family != 0 {
            let om = pg::operator_strategy(a.operator, tc.btree_family)?;
            om as i64
        } else {
            0
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct RangeRelation {
    pub(crate) count: i64,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) oid: u64,
}
impl RangeRelation {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ho = pg::relation_open(a.oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
        let hp = ho;
        let ixs = unsafe { sift_scope_read_indexes((hp).cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?;
        let buf = pg::alloc(192 * 8)?;
        let mut cnt = 0i64;
        for i in 0..list_length(ixs.cast()) as i64 {
            let ir_a = pg::relation_open(
                crate::plan::host::client::list_oid(ixs.cast(), i),
                sift_pg_base::pg::LockMode::ACCESS_SHARE,
                1,
            )?;
            if !ir_a.is_null() {
                let _ = collect_legs_buf(ir_a, buf.cast(), &mut cnt)?;
                pg::relation_close(ir_a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
            }
        }
        pg::relation_close(hp, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        *a = Self {
            relation: buf,
            count: cnt,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct WindowTarget {
    pub(crate) scan: *mut sift_abi::PgNode,
    pub(crate) target: *mut sift_abi::PgNode,
}
impl WindowTarget {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [sa, te] = [a.scan, a.target];
        let te_ex = fd_ptr(te, FD_TARGETENTRY_EXPR);
        let rno = fd_get(te, FD_TARGETENTRY_RESNO);
        let et = pg::expression_info(te_ex)?;
        let pm = new_node(
            8,
            [
                (FD_PARAM_PARAMKIND, 2),
                (FD_PARAM_PARAMID, rno),
                (FD_PARAM_PARAMTYPE, et.ty),
                (FD_PARAM_PARAMTYPMOD, et.typmod as u64),
            ],
        )?;
        fd_set(pm, FD_PARAM_PARAMCOLLID, et.collation);
        fd_set(pm, FD_PARAM_LOCATION, (-1i64) as u64);
        let opno = fd_get(sa, FD_SCALARARRAYOPEXPR_OPNO);
        let coll = fd_get(sa, FD_SCALARARRAYOPEXPR_INPUTCOLLID);
        let sargs = fd_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS);
        let oe = pg::make_op(
            opno,
            16,
            0,
            list_node(sargs.cast(), 0).cast(),
            pm,
            0,
            coll,
            1,
        )?;
        let inn = pg::make_or_copy(19, core::ptr::null_mut())?;
        let sub2 = fd_ptr(list_node(sargs.cast(), 1).cast(), FD_SUBLINK_SUBSELECT);
        fd_set(inn, FD_SUBLINK_SUBLINKTYPE, 2);
        fd_set_ptr(inn, FD_SUBLINK_SUBSELECT, sub2);
        fd_set_ptr(inn, FD_SUBLINK_TESTEXPR, oe);
        fd_set(inn, FD_SUBLINK_LOCATION, (-1i64) as u64);
        a.scan = inn;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct WindowExpr {
    pub(crate) inner: *mut sift_abi::PgNode,
    pub(crate) expression: *mut sift_abi::PgNode,
}
impl WindowExpr {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let [inn, lhs] = [a.inner, a.expression];
        let te = fd_ptr(inn, FD_SUBLINK_TESTEXPR);
        let ss = fd_get(inn, FD_SUBLINK_SUBSELECT);
        let opno = fd_get(te, FD_OPEXPR_OPNO);
        let fnid = fd_get(te, FD_OPEXPR_OPFUNCID);
        let coll = fd_get(te, FD_OPEXPR_INPUTCOLLID);
        let ar = new_node(
            19,
            [
                (FD_SUBLINK_SUBLINKTYPE, 6),
                (FD_SUBLINK_SUBSELECT, ss),
                (FD_SUBLINK_LOCATION, (-1i64) as u64),
            ],
        )?;
        let cp = pg::ast_copy(lhs)?;
        let sa = new_node(
            18,
            [
                (FD_SCALARARRAYOPEXPR_OPNO, opno),
                (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
                (FD_SCALARARRAYOPEXPR_USEOR, 1),
                (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
            ],
        )?;
        fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, pg::list2(cp, ar)?);
        fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
        a.inner = sa;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct DatumLayout {
    pub(crate) layout: u64,
    pub(crate) datum: u64,
    pub(crate) type_id: u64,
}
impl DatumLayout {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let (mut ln, mut bv) = (-1i64, 0i64);
        if a.type_id != 0 {
            let ti = pg::type_layout(a.type_id as u32)?;
            ln = ti.len;
            bv = ti.byval as i64;
        }
        let ap = pg::copy_datum(a.datum, bv, ln)?;
        a.layout = ap;
        Ok(())
    }
}
