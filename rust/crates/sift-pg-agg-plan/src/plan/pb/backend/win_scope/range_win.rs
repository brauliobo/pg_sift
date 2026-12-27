#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{new_node, read_fields};
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

#[derive(Default)]
pub(crate) struct CombineValues {
    pub(crate) left: f64,
    pub(crate) right: f64,
    pub(crate) state: *mut core::ffi::c_void,
    pub(crate) function: *mut core::ffi::c_void,
}
impl CombineValues {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.left = bridge::combine_values(a.state, a.function, a.left, a.right)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct SetFrame {
    pub(crate) start: i64,
    pub(crate) end: i64,
    pub(crate) offset: i64,
    pub(crate) spec: *mut core::ffi::c_void,
    pub(crate) flags: u64,
}
impl SetFrame {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::set_frame(a.spec, a.start, a.end, a.offset, a.flags)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct AllocateWindow {
    pub(crate) partitions: i64,
    pub(crate) ordering: i64,
    pub(crate) functions: i64,
    pub(crate) spec: *mut core::ffi::c_void,
}
impl AllocateWindow {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::allocate_window(a.spec, a.partitions, a.ordering, a.functions)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ScaledNumeric {
    pub(crate) scale: i64,
    pub(crate) precision: i64,
    pub(crate) value: u64,
    pub(crate) datum: u64,
}
impl ScaledNumeric {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.value = bridge::scaled_numeric(a.datum, a.scale, a.precision)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct RunWindow {
    pub(crate) context: *mut core::ffi::c_void,
    pub(crate) spec: *mut core::ffi::c_void,
    pub(crate) source: *mut core::ffi::c_void,
    pub(crate) cycle: *mut core::ffi::c_void,
    pub(crate) emit: *mut core::ffi::c_void,
    pub(crate) argument: *mut core::ffi::c_void,
}
impl RunWindow {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.context = pg_leaf::window_run(a.context, a.spec, a.source, a.cycle, a.emit, a.argument)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Periods {
    pub(crate) spec: *mut core::ffi::c_void,
    pub(crate) keys: *mut core::ffi::c_void,
    pub(crate) extra: *mut core::ffi::c_void,
}
impl Periods {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let s = a.spec;
        let mut ex = ptr::null_mut();
        if !a.extra.is_null() {
            read_fields!(
                s,
                ntd = FD_SCOPESPEC_NTOPK_DIMS,
                lc = FD_SCOPESPEC_LIST_CUBE,
                nbb = FD_SCOPESPEC_NBIN_BANDS,
                tde = FD_SCOPESPEC_TOPK_DIM_EXPRS,
                msv = FD_SCOPESPEC_MAP_SLOT_VALS,
                bbv = FD_SCOPESPEC_BIN_BAND_VALS,
                lfv = FD_SCOPESPEC_LC_FILTER_VALS
            );
            let mut qs = ptr::null_mut();
            for k in 0..ntd as i64 {
                qs = pg_leaf::append(
                    qs,
                    u2p(fd_get(bridge::topk_dimension(s, k), FD_SCOPETOPKDIM_QUALS)),
                )?;
            }
            let items = if lc != 0 || (nbb as i64) > 0 {
                pg_leaf::list5(a.extra, qs, u2p(tde), u2p(msv), u2p(bbv))?
            } else {
                pg_leaf::list4(a.extra, qs, u2p(tde), u2p(msv))?
            };
            ex = if lc != 0 {
                pg_leaf::append(items, u2p(lfv))?
            } else {
                items
            };
        }
        let [mm, pl] = fd_batch(s, [FD_SCOPESPEC_MAP_MEAS, FD_SCOPESPEC_PERIOD_LABELS]);
        let dp = u2p(invoke::call!(sift_agg_scope_dim_pack, ptr_ptr, p2u(s))?);
        a.spec = pg_leaf::list5(a.keys, u2p(mm), dp, u2p(pl), ex)?;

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
        let sp = pg_leaf::alloc_zero(672)?;
        fd_set_batch(
            sp,
            [
                (FD_SCOPESPEC_MAP_MEAS, list_ptr(pk, 1)),
                (FD_SCOPESPEC_PERIOD_LABELS, list_ptr(pk, 3)),
            ],
        );
        let d = if list_length(pk) >= 3 {
            list_ptr(pk, 2)
        } else {
            0
        };
        invoke::call!(sift_agg_scope_dim_unpack, void_ptr_ptr, d, p2u(sp))?;
        a.keys = sp.cast();

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct SetPeriods {
    pub(crate) count: i64,
    pub(crate) spec: *mut core::ffi::c_void,
    pub(crate) extra: *mut core::ffi::c_void,
}
impl SetPeriods {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [s, ex] = [a.spec, a.extra];
        let n = list_length(ex.cast());
        fd_set_batch(
            s,
            [
                (FD_SCOPESPEC_TOPK_DIM_EXPRS, list_ptr(ex.cast(), 2)),
                (
                    FD_SCOPESPEC_MAP_SLOT_VALS,
                    if n >= 4 { list_ptr(ex.cast(), 3) } else { 0 },
                ),
                (
                    FD_SCOPESPEC_BIN_BAND_VALS,
                    if n >= 5 { list_ptr(ex.cast(), 4) } else { 0 },
                ),
                (
                    FD_SCOPESPEC_LC_FILTER_VALS,
                    if n >= 6 { list_ptr(ex.cast(), 5) } else { 0 },
                ),
            ],
        );
        a.count = fd_get(s, FD_SCOPESPEC_NPERIODS) as i64;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WindowDimensionQuals {
    pub(crate) count: i64,
    pub(crate) spec: *mut core::ffi::c_void,
    pub(crate) quals: *mut core::ffi::c_void,
}
impl WindowDimensionQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        for k in 0..a.count {
            fd_set(
                bridge::topk_dimension(a.spec, k),
                FD_SCOPETOPKDIM_QUALS,
                list_ptr(a.quals.cast(), k),
            );
        }

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FindIndexes {
    pub(crate) relation: *mut core::ffi::c_void,
    pub(crate) first_am: u64,
    pub(crate) second_am: u64,
}
impl FindIndexes {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let il = pg_leaf::relation_indexes(a.relation)?;
        let mut ixs = ptr::null_mut();
        for i in 0..list_length(il.cast()) as i64 {
            let ix = crate::plan::host::client::list_oid(il.cast(), i);
            let am = pg_leaf::relation_am(ix)?;
            if am == a.first_am || am == a.second_am {
                let sy = pg_leaf::lookup_index(ix, 0)?;
                if sy.found != 0 && (sy.flags & 12) == 12 {
                    ixs = pg_leaf::append_oid(ixs, ix)?;
                }
            }
        }
        a.relation = ixs;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WindowSafe {
    pub(crate) query: *mut core::ffi::c_void,
    pub(crate) safe: u64,
}
impl WindowSafe {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let arg = [p2u(a.query)];
        a.safe = u64::from(
            invoke::call!(
                sift_scope_run,
                u64_u32_ptr_ptr_ptr_int_ptr,
                60,
                0,
                p2u(pb_cb(10)),
                p2u(arg.as_ptr().cast()),
                1,
                0
            )? != 0,
        );

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WindowStep {
    pub(crate) state: *mut core::ffi::c_void,
    pub(crate) ready: u64,
}
impl WindowStep {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.ready = bridge::window_step(a.state)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CheckDateBin {
    pub(crate) stride: u64,
}
impl CheckDateBin {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        pg_leaf::datebin_check(a.stride)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct AverageNumeric {
    pub(crate) aggregate: *mut core::ffi::c_void,
    pub(crate) datum: u64,
}
impl AverageNumeric {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.datum = bridge::average_numeric(a.aggregate)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct DateRange {
    pub(crate) low: f64,
    pub(crate) high: f64,
    pub(crate) expression: *mut core::ffi::c_void,
    pub(crate) valid: u64,
}
impl DateRange {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ap = pg_leaf::range_dates(a.expression)?;
        *a = Self {
            valid: ap.valid,
            low: ap.lo,
            high: ap.hi,
            ..Default::default()
        };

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

        let tc = pg_leaf::type_cache(a.type_id, 0x200)?;
        a.strategy = if tc.btree_family != 0 {
            let om = pg_leaf::operator_strategy(a.operator, tc.btree_family)?;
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
    pub(crate) relation: *mut core::ffi::c_void,
    pub(crate) oid: u64,
}
impl RangeRelation {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ho = pg_leaf::relation_open(a.oid, 1, 0)?;
        let hp = ho;
        let ixs = u2p(invoke::call!(sift_scope_read_indexes, ptr_ptr, p2u(hp))?);
        let buf = pg_leaf::alloc(192 * 8)?;
        let mut cnt = 0i64;
        for i in 0..list_length(ixs.cast()) as i64 {
            let ir_a =
                pg_leaf::relation_open(crate::plan::host::client::list_oid(ixs.cast(), i), 1, 1)?;
            if !ir_a.is_null() {
                let _ = collect_legs_buf(ir_a, buf.cast(), &mut cnt)?;
                pg_leaf::relation_close(ir_a, 1)?;
            }
        }
        pg_leaf::relation_close(hp, 1)?;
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
    pub(crate) scan: *mut core::ffi::c_void,
    pub(crate) target: *mut core::ffi::c_void,
}
impl WindowTarget {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [sa, te] = [a.scan, a.target];
        let [te_ex, rno] = fd_batch(te, [FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNO]);
        let et = pg_leaf::expression_info(u2p(te_ex))?;
        let pm = new_node(
            8,
            [
                (FD_PARAM_PARAMKIND, 2),
                (FD_PARAM_PARAMID, rno),
                (FD_PARAM_PARAMTYPE, et.ty),
                (FD_PARAM_PARAMTYPMOD, et.typmod as u64),
            ],
        )?;
        fd_set_batch(
            pm,
            [
                (FD_PARAM_PARAMCOLLID, et.collation),
                (FD_PARAM_LOCATION, (-1i64) as u64),
            ],
        );
        read_fields!(
            sa,
            opno = FD_SCALARARRAYOPEXPR_OPNO,
            coll = FD_SCALARARRAYOPEXPR_INPUTCOLLID,
            sargs = FD_SCALARARRAYOPEXPR_ARGS
        );
        let oe = pg_leaf::make_op(
            opno,
            16,
            0,
            u2p(list_ptr(u2p(sargs).cast(), 0)),
            pm,
            0,
            coll,
            1,
        )?;
        let inn = pg_leaf::make_or_copy(19, core::ptr::null_mut())?;
        let sub2 = fd_get(u2p(list_ptr(u2p(sargs).cast(), 1)), FD_SUBLINK_SUBSELECT);
        fd_set_batch(
            inn,
            [
                (FD_SUBLINK_SUBLINKTYPE, 2),
                (FD_SUBLINK_SUBSELECT, sub2),
                (FD_SUBLINK_TESTEXPR, p2u(oe)),
                (FD_SUBLINK_LOCATION, (-1i64) as u64),
            ],
        );
        a.scan = inn;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WindowExpr {
    pub(crate) inner: *mut core::ffi::c_void,
    pub(crate) expression: *mut core::ffi::c_void,
}
impl WindowExpr {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [inn, lhs] = [a.inner, a.expression];
        let [te, ss] = fd_batch(inn, [FD_SUBLINK_TESTEXPR, FD_SUBLINK_SUBSELECT]);
        read_fields!(
            u2p(te),
            opno = FD_OPEXPR_OPNO,
            fnid = FD_OPEXPR_OPFUNCID,
            coll = FD_OPEXPR_INPUTCOLLID
        );
        let ar = new_node(
            19,
            [
                (FD_SUBLINK_SUBLINKTYPE, 6),
                (FD_SUBLINK_SUBSELECT, ss),
                (FD_SUBLINK_LOCATION, (-1i64) as u64),
            ],
        )?;
        let cp = pg_leaf::ast_copy(lhs)?;
        let sa = new_node(
            18,
            [
                (FD_SCALARARRAYOPEXPR_OPNO, opno),
                (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
                (FD_SCALARARRAYOPEXPR_USEOR, 1),
                (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
            ],
        )?;
        fd_set_batch(
            sa,
            [
                (FD_SCALARARRAYOPEXPR_ARGS, p2u(pg_leaf::list2(cp, ar)?)),
                (FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64),
            ],
        );
        a.inner = sa;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Overflow {}
impl Overflow {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let _ = a;
        pg_leaf::bigint_overflow()?;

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
            let ti = pg_leaf::type_layout(a.type_id as u32)?;
            ln = ti.len;
            bv = ti.byval as i64;
        }
        let ap = pg_leaf::copy_datum(a.datum, bv, ln)?;
        a.layout = ap;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct IntDatum {
    pub(crate) value: i64,
    pub(crate) datum: u64,
    pub(crate) type_id: u64,
}
impl IntDatum {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        // sift_int_key_datum
        a.datum = if a.type_id == 21 {
            a.value as i16 as u16 as u64
        } else if a.type_id == 23 || a.type_id == 1082 {
            a.value as i32 as u32 as u64
        } else {
            a.value as u64
        };

        Ok(())
    }
}
