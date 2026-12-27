#![allow(unused_imports)]
use super::*;
use crate::plan::host::inlines::{pack, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

#[derive(Default)]
pub(crate) struct FuseArm {
    pub(crate) count: i64,
    pub(crate) keys: i64,
    pub(crate) columns: i64,
    pub(crate) groups: i64,
    pub(crate) arm: *mut c_void,
    pub(crate) spec: *mut c_void,
    pub(crate) flags: u64,
}
impl FuseArm {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        read_fields!(
            a.arm,
            s0 = FD_SIFTAGGFUSEARM_SPEC,
            l0 = FD_SIFTAGGFUSEARM_LEAD_ATT,
            k0 = FD_SIFTAGGFUSEARM_KEY_SET_N
        );
        read_fields!(
            a.spec,
            s1 = FD_SIFTAGGFUSEARM_SPEC,
            l1 = FD_SIFTAGGFUSEARM_LEAD_ATT,
            k1 = FD_SIFTAGGFUSEARM_KEY_SET_N
        );
        let [q0, e0] = fd_batch(u2p(s0), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
        let [q1, e1] = fd_batch(u2p(s1), [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
        let p0 = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(e0)));
        let p1 = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(e1)));
        *a = Self {
            arm: u2p(q0),
            spec: u2p(q1),
            flags: p0 | (p1 << 1),
            count: l0 as i64,
            keys: l1 as i64,
            columns: k0 as i64,
            groups: k1 as i64,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ArmKeys {
    pub(crate) count: i64,
    pub(crate) arm: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) spec: *mut c_void,
    pub(crate) valid: u64,
    pub(crate) table: u64,
}
impl ArmKeys {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [ar, rl, sp] = [a.arm, a.relation, a.spec];
        let tb = a.table != 0;
        let relation_info = inspect::relation_info(rl);
        let rid = relation_info.oid;
        let ops = u2p(invoke::call!(
            sift_store_ops_for_oid,
            ptr_u32_bool,
            rid,
            u64::from(tb)
        )?);
        read_fields!(
            sp,
            np = FD_SIFTAGGSPEC_NPARTS,
            iq = FD_SIFTAGGSPEC_INDEXQUAL,
            jq = FD_SIFTAGGSPEC_JSONQUAL
        );
        let la = if np > 0 {
            0
        } else {
            let features = inspect::features(ops);
            if (features.order & (1 << 10)) != 0 {
                let ins = [rid, u64::from(tb)];
                let mut la_a = SiftApArgs::default();
                la_a.u[0] = 7;
                la_a.u[1] = 12;
                la_a.p[0] = ops;
                la_a.p[2] = ins.as_ptr().cast_mut().cast();
                operations::scope_exec(&mut la_a)?;
                la_a.u[0] as i64
            } else {
                0
            }
        };
        let opf = if la > 0 {
            let relation_attr = inspect::relation_attr(rl, la);
            rel_opf(rl, tb, la, relation_attr.ty)?
        } else {
            0
        };
        fd_set_batch(
            ar,
            [
                (FD_SIFTAGGFUSEARM_SPEC, p2u(sp)),
                (FD_SIFTAGGFUSEARM_LEAD_ATT, la as u64),
                (FD_SIFTAGGFUSEARM_QUALS, iq),
                (FD_SIFTAGGFUSEARM_JSONQUAL, jq),
            ],
        );
        fd_set_batch(
            ar,
            [
                (FD_SIFTAGGFUSEARM_MAY_UNION, p2u(pb_cb(11))),
                (FD_SIFTAGGFUSEARM_KEY_SET_N, 0),
            ],
        );
        *a = Self {
            arm: u2p(iq),
            valid: opf,
            count: la,
            ..Default::default()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct KeySpans {
    pub(crate) count: i64,
    pub(crate) arm: *mut c_void,
    pub(crate) keys: *mut c_void,
    pub(crate) spans: *mut c_void,
}
impl KeySpans {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::tail::set_key_spans(a.arm, a.keys, a.spans, a.count)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct TimeZone {
    pub(crate) name: *mut c_void,
}
impl TimeZone {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ap = pg_leaf::timezone(a.name)?;
        a.name = ap;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ZoneText {
    pub(crate) constant: *mut c_void,
    pub(crate) valid: u64,
}
impl ZoneText {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ta = pg_leaf::text_cstring(fd_get(a.constant, FD_CONST_CONSTVALUE))?;
        let tz = invoke::call!(sift_agg_resolve_tz, ptr_ptr, p2u(ta))?;
        a.valid = u64::from(tz != 0 && invoke::call!(zone_is_utc, bool_ptr, tz)? != 0);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CalendarStep {
    pub(crate) micros: i64,
    pub(crate) zone: *mut c_void,
    pub(crate) step: *mut c_void,
    pub(crate) flags: u64,
}
impl CalendarStep {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        fd_set(a.step, FD_SIFTAGGSTEP_US, a.micros as u64);
        let z = if a.micros > 0 && a.flags != 0 {
            p2u(pg_leaf::session_zone(a.zone)?)
        } else {
            0
        };
        fd_set(a.step, FD_SIFTAGGSTEP_ZONE, z);

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct PrepareBatch {
    pub(crate) count: i64,
    pub(crate) state: *mut c_void,
    pub(crate) batch: *mut c_void,
    pub(crate) slot: *mut c_void,
    pub(crate) values: *mut c_void,
    pub(crate) context: *mut c_void,
    pub(crate) ready: u64,
}
impl PrepareBatch {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let batch = bridge::prepare_batch(a.state, a.batch, a.slot, a.values)?;
        *a = Self {
            state: batch.data,
            batch: batch.valid,
            slot: batch.mask,
            values: batch.offsets,
            context: batch.active,
            ready: batch.rows,
            count: batch.micros,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FinishBatch {
    pub(crate) state: *mut c_void,
    pub(crate) rows: u64,
    pub(crate) flags: u64,
}
impl FinishBatch {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::finish_batch(a.state, a.rows, a.flags)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ExtractJson {
    pub(crate) source: *mut c_void,
    pub(crate) output: *mut c_void,
    pub(crate) value: u64,
    pub(crate) type_id: u64,
    pub(crate) column: u64,
    pub(crate) flags: u64,
}
impl ExtractJson {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.value = bridge::extract_json(a.source, a.output, a.type_id, a.column, a.flags)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct JsonCast {
    pub(crate) source: *mut c_void,
    pub(crate) output: *mut c_void,
    pub(crate) type_id: u64,
    pub(crate) column: u64,
    pub(crate) flags: u64,
}
impl JsonCast {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::check_json_cast(a.source, a.output, a.type_id, a.column, a.flags)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct NumericCast {
    pub(crate) value: f64,
    pub(crate) type_id: u64,
}
impl NumericCast {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::check_numeric_cast(a.type_id, a.value)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct GateContext {
    pub(crate) count: i64,
    pub(crate) keys: i64,
    pub(crate) cohort: *mut c_void,
    pub(crate) same_keys: u64,
}
impl GateContext {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let cx = pg_leaf::small_context(
            ptr::null_mut(),
            c"sift fuse gate check".as_ptr().cast_mut().cast(),
        )?;
        read_fields!(
            a.cohort,
            sk = FD_SIFTAGGFUSECOHORT_SAME_KEYS,
            na = FD_SIFTAGGFUSECOHORT_NARMS,
            uk = FD_SIFTAGGFUSECOHORT_UNION_KEYS_N
        );
        *a = Self {
            cohort: cx,
            same_keys: sk,
            count: na as i64,
            keys: uk as i64,
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CohortArm {
    pub(crate) index: i64,
    pub(crate) cohort: *mut c_void,
    pub(crate) quals: *mut sift_abi::PgList,
    pub(crate) flags: u64,
}
impl CohortArm {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let ar = u2p(arr_rw(
            fd_addr(a.cohort, FD_SIFTAGGFUSECOHORT_ARMS),
            8,
            a.index as u64,
            false,
            0,
        ));
        let sp = u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC));
        let [iq, ext] = fd_batch(sp, [FD_SIFTAGGSPEC_INDEXQUAL, FD_SIFTAGGSPEC_EXT]);
        let pp = u64::from(crate::plan::host::inlines::sift_agg_ext_piped(u2p(ext)));
        *a = Self {
            cohort: sp,
            quals: u2p(iq).cast(),
            flags: pp,
            ..Default::default()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct GateClause {
    pub(crate) root: *mut c_void,
    pub(crate) arm: *mut c_void,
    pub(crate) clause: *mut c_void,
    pub(crate) accepted: u64,
}
impl GateClause {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.accepted = bridge::make_clause(a.root.cast(), a.arm, a.clause)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CohortInfo {
    pub(crate) count: i64,
    pub(crate) cohort: *mut c_void,
    pub(crate) same_keys: u64,
}
impl CohortInfo {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [sk, na] = fd_batch(
            a.cohort,
            [FD_SIFTAGGFUSECOHORT_SAME_KEYS, FD_SIFTAGGFUSECOHORT_NARMS],
        );
        *a = Self {
            same_keys: sk,
            count: na as i64,
            ..Default::default()
        };

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FuseScanArm {
    pub(crate) index: i64,
    pub(crate) arm: *mut c_void,
    pub(crate) spec: *mut c_void,
    pub(crate) scan: u64,
}
impl FuseScanArm {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let sp = if a.scan != 0 {
            // SiftAggScanArm array
            let arm = (p2u(a.spec) + (a.index as u64) * 40) as usize as *mut c_void; // verify sizeof(SiftAggScanArm)!
            u2p(fd_get(arm, FD_SIFTAGGSCANARM_SPEC))
        } else {
            let ar = u2p(arr_rw(
                fd_addr(a.arm, FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                a.index as u64,
                false,
                0,
            ));
            u2p(fd_get(ar, FD_SIFTAGGFUSEARM_SPEC))
        };
        a.arm = u2p(fd_get(sp, FD_SIFTAGGSPEC_INDEXQUAL));

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ArmQuals {
    pub(crate) cohort: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) quals: *mut sift_abi::PgList,
}
impl ArmQuals {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        let [c, sr, base_q] = [a.cohort, a.relation, a.quals.cast()];
        let ld = u2p(arr_rw(
            fd_addr(c, FD_SIFTAGGFUSECOHORT_ARMS),
            8,
            0,
            false,
            0,
        ));
        let un = fd_get(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N) as usize;
        let la = fd_get(ld, FD_SIFTAGGFUSEARM_LEAD_ATT) as i64;
        a.cohort = base_q;
        if un == 0 || la <= 0 {
            return Ok(());
        }
        let [s_ix, s_hp] = fd_batch(sr, [FD_SIFTAGGSCANSRC_INDEX, FD_SIFTAGGSCANSRC_HEAP]);
        let rl = u2p(if s_ix != 0 { s_ix } else { s_hp });
        let relation_attr = inspect::relation_attr(rl, la);
        let ty = relation_attr.ty;
        let spans = fd_addr(c, FD_SIFTAGGFUSECOHORT_UNION_KEYS_SPAN);
        let mut el = [0u64; 64];
        for i in 0..un.min(64) {
            let lo = arr_rw(spans, 8, (2 * i) as u64, false, 0) as i64;
            let hi = arr_rw(spans, 8, (2 * i + 1) as u64, false, 0) as i64;
            if hi - 1 != lo {
                return Ok(());
            }
            el[i] = if matches!(ty, 20 | 1114 | 1184) {
                lo as u64
            } else if ty == 21 {
                lo as i16 as u16 as u64
            } else {
                lo as i32 as u32 as u64
            };
        }
        let opf = rel_opf(rl, s_ix == 0, la, ty)?;
        let ono = if opf != 0 {
            let om = pg_leaf::family_member(opf, ty, ty, 3)?;
            om
        } else {
            0
        };
        if ono == 0 {
            return Ok(());
        }
        let ti = pg_leaf::type_layout(ty as u32)?;
        let ca = pg_leaf::construct_array(
            el.as_mut_ptr().cast(),
            core::ptr::null_mut(),
            ty,
            ti.byval | (ti.align << 8),
            un as i64,
            ti.len,
        )?;
        let mv = pg_leaf::make_var(
            sift_pg_sys::pg_layout().index_var as u32 as u64,
            la,
            ty,
            -1,
            0,
            0,
        )?;
        let aty = pg_leaf::type_array(ty as u32)?;
        let arr_c = pg_leaf::make_const(aty, -1, 0, -1, p2u(ca), 0, 0)?;
        let oa = pg_leaf::operator_info(ono)?;
        let sa = pg_leaf::make_or_copy(18, core::ptr::null_mut())?;
        fd_set_batch(
            sa,
            [
                (FD_SCALARARRAYOPEXPR_OPNO, ono),
                (FD_SCALARARRAYOPEXPR_OPFUNCID, oa.function),
                (FD_SCALARARRAYOPEXPR_USEOR, 1),
                (FD_SCALARARRAYOPEXPR_ARGS, p2u(pg_leaf::list2(mv, arr_c)?)),
            ],
        );
        fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
        let cp = pg_leaf::copy_list(base_q)?;
        a.cohort = pg_leaf::append(cp, sa)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ScanKeys {
    pub(crate) root: *mut c_void,
    pub(crate) relation: *mut c_void,
    pub(crate) spec: *mut c_void,
    pub(crate) keys: *mut sift_abi::PgList,
    pub(crate) quals: *mut c_void,
    pub(crate) same_keys: u64,
}
impl ScanKeys {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        a.root = bridge::scan_keys(a.root, a.relation, a.spec, a.keys, a.quals, a.same_keys)?;

        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct ArmGate {
    pub(crate) index: i64,
    pub(crate) cohort: *mut c_void,
    pub(crate) arm: *mut c_void,
    pub(crate) gate: *mut c_void,
}
impl ArmGate {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;

        bridge::set_arm_gate(a.cohort, a.arm, a.gate, a.index)?;

        Ok(())
    }
}
