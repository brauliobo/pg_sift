use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::inlines;
use crate::plan::host::{inspect, invoke, operations, pg};
use sift_abi::PgList;
#[derive(Default)]
pub(crate) struct FuseArm {
    pub(crate) count: i64,
    pub(crate) keys: i64,
    pub(crate) columns: i64,
    pub(crate) groups: i64,
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl FuseArm {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let s0 = fd_ptr(a.arm, FD_SIFTAGGFUSEARM_SPEC);
        let l0 = fd_get(a.arm, FD_SIFTAGGFUSEARM_LEAD_ATT);
        let k0 = fd_get(a.arm, FD_SIFTAGGFUSEARM_KEY_SET_N);
        let s1 = fd_ptr(a.spec, FD_SIFTAGGFUSEARM_SPEC);
        let l1 = fd_get(a.spec, FD_SIFTAGGFUSEARM_LEAD_ATT);
        let k1 = fd_get(a.spec, FD_SIFTAGGFUSEARM_KEY_SET_N);
        let q0 = fd_ptr(s0, FD_SIFTAGGSPEC_INDEXQUAL);
        let e0 = fd_ptr(s0, FD_SIFTAGGSPEC_EXT);
        let q1 = fd_ptr(s1, FD_SIFTAGGSPEC_INDEXQUAL);
        let e1 = fd_ptr(s1, FD_SIFTAGGSPEC_EXT);
        let p0 = u64::from(inlines::sift_agg_ext_piped(e0));
        let p1 = u64::from(inlines::sift_agg_ext_piped(e1));
        *a = Self {
            arm: q0,
            spec: q1,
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
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) spec: *mut sift_abi::PgNode,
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
        let ops = invoke::ptr_u32_bool(
            sift_store_ops_for_oid as *mut sift_abi::PgNode,
            rid,
            u64::from(tb),
        )?;
        let np = fd_get(sp, FD_SIFTAGGSPEC_NPARTS);
        let iq = fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL);
        let jq = fd_ptr(sp, FD_SIFTAGGSPEC_JSONQUAL);
        let la = if np > 0 {
            0
        } else {
            let features = inspect::features(ops);
            if (features.order & (1 << 10)) != 0 {
                let ins = [rid, u64::from(tb)];
                let mut la_a = crate::plan::host::operations::ApScopeExec::default();
                la_a.action = 7;
                la_a.mode = 12;
                la_a.scope = ops.cast();
                la_a.context = ins.as_ptr().cast_mut().cast();
                operations::scope_exec(&mut la_a)?;
                la_a.action as i64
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
        fd_set_ptr(ar, FD_SIFTAGGFUSEARM_SPEC, sp);
        fd_set(ar, FD_SIFTAGGFUSEARM_LEAD_ATT, la as u64);
        fd_set_ptr(ar, FD_SIFTAGGFUSEARM_QUALS, iq);
        fd_set_ptr(ar, FD_SIFTAGGFUSEARM_JSONQUAL, jq);
        fd_set_ptr(ar, FD_SIFTAGGFUSEARM_MAY_UNION, pb_cb(11));
        fd_set(ar, FD_SIFTAGGFUSEARM_KEY_SET_N, 0);
        *a = Self {
            arm: iq,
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
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) keys: *mut sift_abi::PgNode,
    pub(crate) spans: *mut sift_abi::PgNode,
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
    pub(crate) name: *mut sift_abi::PgNode,
}
impl TimeZone {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ap = pg::timezone(a.name)?;
        a.name = ap;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ZoneText {
    pub(crate) constant: *mut sift_abi::PgNode,
    pub(crate) valid: u64,
}
impl ZoneText {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let ta = pg::text_cstring(fd_get(a.constant, FD_CONST_CONSTVALUE))?;
        let tz = invoke::ptr_ptr(sift_agg_resolve_tz as *mut sift_abi::PgNode, ta)?;
        a.valid = u64::from(
            !tz.is_null() && invoke::bool_ptr(zone_is_utc as *mut sift_abi::PgNode, tz)? != 0,
        );
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct CalendarStep {
    pub(crate) micros: i64,
    pub(crate) zone: *mut sift_abi::PgNode,
    pub(crate) step: *mut sift_abi::PgNode,
    pub(crate) flags: u64,
}
impl CalendarStep {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        fd_set(a.step, FD_SIFTAGGSTEP_US, a.micros as u64);
        let z = if a.micros > 0 && a.flags != 0 {
            pg::session_zone(a.zone)?
        } else {
            core::ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        fd_set_ptr(a.step, FD_SIFTAGGSTEP_ZONE, z);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct PrepareBatch {
    pub(crate) count: i64,
    pub(crate) state: *mut sift_abi::PgNode,
    pub(crate) batch: *mut sift_abi::PgNode,
    pub(crate) slot: *mut sift_abi::PgNode,
    pub(crate) values: *mut sift_abi::PgNode,
    pub(crate) context: *mut sift_abi::PgNode,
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
    pub(crate) state: *mut sift_abi::PgNode,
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
    pub(crate) source: *mut sift_abi::PgNode,
    pub(crate) output: *mut sift_abi::PgNode,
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
    pub(crate) source: *mut sift_abi::PgNode,
    pub(crate) output: *mut sift_abi::PgNode,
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
    pub(crate) cohort: *mut sift_abi::PgNode,
    pub(crate) same_keys: u64,
}
impl GateContext {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let cx = pg::small_context(
            ptr::null_mut(),
            c"sift fuse gate check".as_ptr().cast_mut().cast(),
        )?;
        let sk = fd_get(a.cohort, FD_SIFTAGGFUSECOHORT_SAME_KEYS);
        let na = fd_get(a.cohort, FD_SIFTAGGFUSECOHORT_NARMS);
        let uk = fd_get(a.cohort, FD_SIFTAGGFUSECOHORT_UNION_KEYS_N);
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
    pub(crate) cohort: *mut sift_abi::PgNode,
    pub(crate) quals: *mut PgList,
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
        let sp = field_pointer(ar, FD_SIFTAGGFUSEARM_SPEC);
        let iq = fd_ptr(sp, FD_SIFTAGGSPEC_INDEXQUAL);
        let ext = fd_ptr(sp, FD_SIFTAGGSPEC_EXT);
        let pp = u64::from(inlines::sift_agg_ext_piped(ext));
        *a = Self {
            cohort: sp,
            quals: iq.cast(),
            flags: pp,
            ..Default::default()
        };
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct GateClause {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) clause: *mut sift_abi::PgNode,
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
    pub(crate) cohort: *mut sift_abi::PgNode,
    pub(crate) same_keys: u64,
}
impl CohortInfo {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sk = fd_get(a.cohort, FD_SIFTAGGFUSECOHORT_SAME_KEYS);
        let na = fd_get(a.cohort, FD_SIFTAGGFUSECOHORT_NARMS);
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
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) scan: u64,
}
impl FuseScanArm {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        let sp = if a.scan != 0 {
            let arm = (p2u(a.spec) + (a.index as u64) * 40) as usize as *mut sift_abi::PgNode; // verify sizeof(SiftAggScanArm)!
            field_pointer(arm, FD_SIFTAGGSCANARM_SPEC)
        } else {
            let ar = u2p(arr_rw(
                fd_addr(a.arm, FD_SIFTAGGFUSECOHORT_ARMS),
                8,
                a.index as u64,
                false,
                0,
            ));
            field_pointer(ar, FD_SIFTAGGFUSEARM_SPEC)
        };
        a.arm = field_pointer(sp, FD_SIFTAGGSPEC_INDEXQUAL);
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ArmQuals {
    pub(crate) cohort: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) quals: *mut PgList,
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
        let s_ix = fd_ptr(sr, FD_SIFTAGGSCANSRC_INDEX);
        let s_hp = fd_ptr(sr, FD_SIFTAGGSCANSRC_HEAP);
        let rl = if !s_ix.is_null() { s_ix } else { s_hp };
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
        let opf = rel_opf(rl, s_ix.is_null(), la, ty)?;
        let ono = if opf != 0 {
            let om = pg::family_member(opf, ty, ty, 3)?;
            om
        } else {
            0
        };
        if ono == 0 {
            return Ok(());
        }
        let ti = pg::type_layout(ty as u32)?;
        let ca = pg::construct_array(
            el.as_mut_ptr().cast(),
            core::ptr::null_mut(),
            ty,
            ti.byval | (ti.align << 8),
            un as i64,
            ti.len,
        )?;
        let mv = pg::make_var(
            sift_pg_sys::pg_layout().index_var as u32 as u64,
            la,
            ty,
            -1,
            0,
            0,
        )?;
        let aty = pg::type_array(ty as u32)?;
        let arr_c = pg::make_const(aty, -1, 0, -1, (ca) as usize as u64, 0, 0)?;
        let oa = pg::operator_info(ono)?;
        let sa = pg::make_or_copy(18, core::ptr::null_mut())?;
        fd_set(sa, FD_SCALARARRAYOPEXPR_OPNO, ono);
        fd_set(sa, FD_SCALARARRAYOPEXPR_OPFUNCID, oa.function);
        fd_set(sa, FD_SCALARARRAYOPEXPR_USEOR, 1);
        fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, pg::list2(mv, arr_c)?);
        fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
        let cp = pg::copy_list(base_q)?;
        a.cohort = pg::append(cp, sa)?;
        Ok(())
    }
}
#[derive(Default)]
pub(crate) struct ScanKeys {
    pub(crate) root: *mut sift_abi::PgNode,
    pub(crate) relation: *mut sift_abi::PgNode,
    pub(crate) spec: *mut sift_abi::PgNode,
    pub(crate) keys: *mut PgList,
    pub(crate) quals: *mut sift_abi::PgNode,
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
    pub(crate) cohort: *mut sift_abi::PgNode,
    pub(crate) arm: *mut sift_abi::PgNode,
    pub(crate) gate: *mut sift_abi::PgNode,
}
impl ArmGate {
    pub(crate) fn execute(&mut self) -> Result<(), sift_host::SiftError> {
        let a = self;
        bridge::set_arm_gate(a.cohort, a.arm, a.gate, a.index)?;
        Ok(())
    }
}
