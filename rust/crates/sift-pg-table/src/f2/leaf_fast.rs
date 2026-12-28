use crate::common::{
    TABLE_ERR_EVENT_TRIGGER_PROTOCOL, TABLE_ERR_UNDEFINED_TABLE, cstr_str, pg_alloc_in,
    raise_pg_err, sift_pg_xid_follows, sift_pg_xid_precedes,
};
use crate::f2::leaf::{
    TransactionIdDidAbort, TransactionIdDidCommit, TransactionIdIsCurrentTransactionId,
    TransactionIdIsInProgress,
};
use crate::host::sift_mem_budget_bytes;
use crate::host::{emit_pg_msg, isolation_uses_xact_snapshot, ptr_at, sift_key_from_tid};
use crate::host::{key_order_check_rs, key_order_notice_rs};
use crate::host::{sift_maint_busy, sift_rel_label};
use crate::host::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::host::{sift_vacuum_rewrite_budget, sift_vacuum_rewrite_cap};
use crate::types::{rd_at, wr_at};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::pg::externs::{
    GetCurrentSubTransactionId, GetOuterUserId, IsInParallelMode, bms_free, bms_is_member,
};
pub use sift_pg_base::pg::server::ActiveSnapshotSet;
use sift_pg_base::sys::{self, pg_layout};
const MOVED_PARTITIONS_BLK: u32 = 0xFFFF_FFFF;
const MOVED_PARTITIONS_OFF: u16 = 0xFFFD;
const MOVED_PARTITIONS_KEY: u64 =
    ((MOVED_PARTITIONS_BLK as u64) << 16) | (MOVED_PARTITIONS_OFF as u64);
use crate::types::RELPERSISTENCE_TEMP;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_pg_base::abi::consts::{
    BTREE_AM_OID, PG_NOTICE, SIFT_BUDGET_MAINT_MEM, SIFT_PAGE_DATA_OFFSET, TBL_WBUF_HDR_PAGE_OFF,
};
use sift_pg_base::abi::consts_shared::PG_LOG;
pub static SIFT_TBL_LOAD_FROM_COPY: AtomicBool = AtomicBool::new(false);
pub static SIFT_TBL_COALESCE: AtomicBool = AtomicBool::new(false);
use sift_pg_base::pg::externs::sift_dead_rewrite_pct;
unsafe extern "C" {
    static IsBinaryUpgrade: bool;
    static IsUnderPostmaster: bool;
    static TransactionXmin: u32;
    static TopMemoryContext: *mut sift_abi::HostMemCtx;
    static CurrentMemoryContext: *mut sift_abi::HostMemCtx;
    static max_parallel_maintenance_workers: c_int;
    static sift_async_maintenance: bool;
    static mut sift_vacuum_parallel_workers: c_int;
    static sift_tbl_max_segments: c_int;
    static sift_tbl_write_buffer_limit: c_int;
    static sift_tbl_wide_rows: bool;
    static sift_tbl_inline_promote: bool;
    static sift_tbl_async_promote: bool;
    static sift_tbl_backpressure: c_int;
    static sift_tbl_hot_update: bool;
    static sift_tbl_bulk_groups: bool;
    static sift_col_table_lookup: bool;
    static sift_col_table_key_table: bool;
    static sift_tbl_compression_spec: *const c_char;
    static sift_tbl_dead_rewrite_pct: c_int;
    static sift_tbl_auto_defrag: bool;
    static sift_tbl_auto_defrag_free_pct: c_int;
    static sift_tbl_auto_defrag_budget: c_int;
    static sift_tbl_auto_defrag_coalesce: bool;
    static sift_tbl_auto_defrag_indexes: bool;
    #[cfg(feature = "testing")]
    static sift_test_bitmap_no_visible: bool;
    #[cfg(feature = "testing")]
    static sift_test_bitmap_bulk_rows: c_int;
    #[cfg(feature = "testing")]
    static sift_test_vacuum_batch_bytes: c_int;
    fn GetOldestMultiXactId() -> u32;
    fn CheckForSerializableConflictOut(
        rel: *mut sift_abi::HostRel,
        xid: u32,
        snap: *mut sift_abi::HostSnap,
    );
    fn SetCurrentStatementStartTimestamp();
    fn GlobalVisCheckRemovableXid(rel: *mut sift_abi::HostRel, xid: u32) -> bool;
    static CacheMemoryContext: *mut sift_abi::HostMemCtx;
    static sift_tbl_f1_ops: c_void;
}
use sift_pg_base::pg::externs::GetCurrentTimestamp;
use sift_pg_base::pg::externs::RecoveryInProgress;
#[inline]
fn f1_guc_val(idx: usize, kind: i64) -> u64 {
    unsafe {
        match (kind, idx) {
            (0, 1) => u64::from(sift_tbl_wide_rows),
            (0, 2) => u64::from(sift_tbl_inline_promote),
            (0, 3) => u64::from(sift_tbl_async_promote),
            (0, 5) => u64::from(sift_tbl_hot_update),
            (0, 6) => u64::from(sift_tbl_bulk_groups),
            (0, 7) => u64::from(sift_col_table_lookup),
            (0, 8) => u64::from(sift_col_table_key_table),
            (0, 11) => u64::from(sift_tbl_auto_defrag),
            (0, 14) => u64::from(sift_tbl_auto_defrag_coalesce),
            (0, 15) => u64::from(sift_tbl_auto_defrag_indexes),
            (1, 0) => u64::from(sift_tbl_write_buffer_limit as u32),
            (1, 4) => u64::from(sift_tbl_backpressure as u32),
            (1, 10) => u64::from(sift_tbl_dead_rewrite_pct as u32),
            (1, 12) => u64::from(sift_tbl_auto_defrag_free_pct as u32),
            (1, 13) => u64::from(sift_tbl_auto_defrag_budget as u32),
            (2, 9) => sift_tbl_compression_spec as usize as u64,
            (2, 16) => c"".as_ptr() as usize as u64,
            _ => 0,
        }
    }
}
pub fn fast_q(op: u32, p0: *const c_void, p1: *const c_void, i0: i64) -> Option<u64> {
    if let Some(v) = crate::f2::tuple::fast_q_ext(op, p0, p1, i0) {
        return Some(v);
    }
    unsafe {
        Some(match op {
            1 => {
                let rd_rel: *const u8 = rd_at(p0, pg_layout().relation_class);
                rd_rel.add(pg_layout().class_name) as usize as u64
            }
            2 => {
                let rd_rel: *const c_void = rd_at(p0, pg_layout().relation_class);
                u64::from(rd_at::<u32>(rd_rel, pg_layout().class_namespace))
            }
            3 => u64::from(rd_at::<u32>(p0, pg_layout().relation_id)),
            4 | 5 => {
                if p0.is_null() {
                    0
                } else {
                    u64::from(rd_at::<u32>(p0, pg_layout().heap_len))
                }
            }
            12 => {
                u64::from(sift_dead_rewrite_pct as u32) | (u64::from(sift_async_maintenance) << 32)
            }
            13 => {
                if i0 < 0 {
                    rd_at::<usize>(p0, crate::types::OPTS) as u64
                } else {
                    f1_guc_val((i0 & 31) as usize, i0 >> 8)
                }
            }
            14 => u64::from(IsBinaryUpgrade),
            16 => {
                let tmfd = p0.cast_mut();
                let x = p1 as usize as u64;
                let fl = (i0 as u64) >> 60;
                if (fl & 1) != 0 {
                    wr_at::<u32>(tmfd, pg_layout().failure_xmax, (x & 0xFFFF_FFFF) as u32);
                    wr_at::<u32>(tmfd, pg_layout().failure_cmax, (x >> 32) as u32);
                }
                if (fl & 2) != 0 {
                    let ip = CItemPointerData::new(((i0 as u64) >> 16) as u32, i0 as u16);
                    wr_at(tmfd, pg_layout().failure_ctid, ip);
                }
                0
            }
            17 => rd_at::<usize>(p0, pg_layout().scan_rel) as u64,
            18 => rd_at::<usize>(p0, pg_layout().scan_snapshot) as u64,
            27 => i64::from(sift_vacuum_parallel_workers) as u64,
            28 => {
                sift_vacuum_parallel_workers = i0 as i32;
                0
            }
            29 => {
                wr_at::<*const c_void>(p0.cast_mut(), pg_layout().alter_cmds, p1);
                0
            }
            30 => {
                if p0.is_null() {
                    0
                } else {
                    u64::from(rd_at::<c_int>(p0, pg_layout().list_length) as u32)
                }
            }
            31 => {
                let elems: *const u64 = rd_at(p0, pg_layout().list_elements);
                (*elems.add(i0 as usize)) & 0xFFFF_FFFF
            }
            32 => {
                let elems: *const u64 = rd_at(p0, pg_layout().list_elements);
                *elems.add(i0 as usize)
            }
            200 => {
                let sub = (i0 & 15) as u32;
                let arg = ((i0 as u64) >> 4) as u32;
                match sub {
                    4 => u64::from(TransactionIdIsInProgress(arg)),
                    5 => u64::from(TransactionIdDidAbort(arg)),
                    6 => u64::from(TransactionIdIsCurrentTransactionId(arg)),
                    7 => u64::from(GlobalVisCheckRemovableXid(p0.cast_mut().cast(), arg)),
                    8 => u64::from(TransactionIdDidCommit(arg)),
                    9 => u64::from(sift_pg_xid_precedes(p0 as usize as u32, arg)),
                    10 => u64::from(sift_pg_xid_follows(p0 as usize as u32, arg)),
                    _ => return None,
                }
            }
            201 => {
                let sn = p0.cast_mut();
                if i0 == 0 {
                    u64::from(rd_at::<u32>(sn, pg_layout().snap_type))
                        | (u64::from(rd_at::<u32>(sn, pg_layout().snap_cid)) << 32)
                } else {
                    let pv = p1 as usize as u64;
                    wr_at::<u32>(sn, pg_layout().snap_xmin, (pv & 0xFFFF_FFFF) as u32);
                    wr_at::<u32>(sn, pg_layout().snap_xmax, (pv >> 32) as u32);
                    wr_at::<u32>(sn, pg_layout().snap_token, ((i0 as u64) >> 4) as u32);
                    0
                }
            }
            202 => match i0 {
                4 => ptr_at(p0.cast_mut(), crate::types::TOMB) as usize as u64,
                13 => {
                    u64::from(rd_at::<u32>(p0, crate::types::RELID))
                        | (u64::from(rd_at::<u32>(p0, crate::types::RELNUMBER)) << 32)
                }
                14 => rd_at::<u64>(p0, crate::types::TOMB + 40),
                _ => 0,
            },
            203 => match i0 {
                0 => u64::from(rd_at::<c_int>(p0, crate::types::NSEGS) as u32),
                1 => rd_at::<u64>(p0, crate::types::META_NEXT_VB),
                _ => u64::from(rd_at::<u32>(p0, crate::types::VERSION)),
            },
            204 => {
                let lo = i0 & 0xFF;
                match lo {
                    0 => BLCKSZ as u64,
                    1 => u64::from(sift_tbl_max_segments as u32),
                    2 => u64::from(SIFT_TBL_LOAD_FROM_COPY.load(Ordering::Relaxed)),
                    4 => {
                        #[cfg(feature = "testing")]
                        {
                            u64::from(sift_test_bitmap_no_visible)
                        }
                        #[cfg(not(feature = "testing"))]
                        {
                            0
                        }
                    }
                    5 => {
                        #[cfg(feature = "testing")]
                        {
                            u64::from(sift_test_bitmap_bulk_rows as u32)
                        }
                        #[cfg(not(feature = "testing"))]
                        {
                            50
                        }
                    }
                    100 => {
                        SIFT_TBL_LOAD_FROM_COPY.store((i0 >> 8) != 0, Ordering::Relaxed);
                        0
                    }
                    101 => {
                        SIFT_TBL_COALESCE.store((i0 >> 8) != 0, Ordering::Relaxed);
                        0
                    }
                    _ => 0,
                }
            }
            209 => {
                if i0 == 7 {
                    rd_at::<usize>(p0, pg_layout().scan_rel) as u64
                } else {
                    rd_at::<usize>(p0, pg_layout().f1_scan_rs) as u64
                }
            }
            210 => sift_key_from_tid(p0.byte_add(pg_layout().heap_self).cast()),
            211 => u64::from(TransactionXmin),
            213 => match i0 {
                3 => {
                    let rd_rel: *const c_void = rd_at(p0, pg_layout().relation_class);
                    let local = rd_at::<u8>(rd_rel, pg_layout().class_relpersistence)
                        == RELPERSISTENCE_TEMP;
                    let ok = IsUnderPostmaster
                        && !IsInParallelMode()
                        && ActiveSnapshotSet()
                        && !local
                        && max_parallel_maintenance_workers > 0;
                    u64::from(ok) | ((max_parallel_maintenance_workers as u64) << 1)
                }
                5 => u64::from(RecoveryInProgress()),
                6 => u64::from(ActiveSnapshotSet()),
                _ => TopMemoryContext as usize as u64,
            },
            214 => match i0 {
                1 => CurrentMemoryContext as usize as u64,
                5 => {
                    #[cfg(feature = "testing")]
                    if sift_test_vacuum_batch_bytes > 0 {
                        return Some(sift_test_vacuum_batch_bytes as u64);
                    }
                    (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2) as u64
                }
                6 => {
                    u64::from(sift_async_maintenance && IsUnderPostmaster && !RecoveryInProgress())
                }
                9 => {
                    let rd_rel: *const c_void = rd_at(p0, pg_layout().relation_class);
                    u64::from(rd_at::<u32>(rd_rel, pg_layout().class_am) == BTREE_AM_OID)
                }
                _ => u64::from(GetOldestMultiXactId()),
            },
            215 => {
                CheckForSerializableConflictOut(
                    p0.cast_mut().cast(),
                    i0 as u32,
                    p1.cast_mut().cast(),
                );
                0
            }
            _ => return None,
        })
    }
}
fn parse_bool_pg(s: &str) -> Option<bool> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let lo = t.to_ascii_lowercase();
    for &y in &["true", "on", "yes", "1"] {
        if y.starts_with(&lo) {
            return Some(true);
        }
    }
    for &n in &["false", "off", "no", "0"] {
        if n.starts_with(&lo) {
            return Some(false);
        }
    }
    None
}
pub fn external_attr(index: i64, desc: *mut c_void, datum: u64) -> Result<u64, SiftError> {
    unsafe {
        let att_p = sys::pg_tupdesc_full_attr(desc.cast(), index as usize);
        let attlen: i16 = sys::pg_att_len(att_p);
        let p = datum as usize as *const u8;
        Ok(u64::from(attlen == -1 && !p.is_null() && *p == 0x01))
    }
}
pub fn identity_member(index: i64, attrs: *mut c_void) -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(bms_is_member((index as i32) + 8, attrs.cast()))) }
}
pub fn free_bitmap(attrs: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        bms_free(attrs.cast());
        Ok(())
    }
}
pub fn key_order_check(relation: *mut c_void, spec: *mut c_void) -> Result<u64, SiftError> {
    let mut output: u64 = Default::default();
    {
        key_order_check_rs(relation.cast(), spec.cast()).map(|p| {
            output = p as usize as u64;
        })
    }?;
    Ok(output)
}
pub fn key_order_notice(relation: *mut c_void, spec: *mut c_void) -> Result<(), SiftError> {
    key_order_notice_rs(relation.cast(), spec.cast()).map(|()| {})
}
pub fn ignored_option(relation: *mut c_void, input_option: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let opt = cstr_str(input_option.cast());
        let rname = cstr_str(
            rd_at::<*const u8>(relation, pg_layout().relation_class)
                .add(pg_layout().class_name)
                .cast(),
        );
        emit_pg_msg(
            PG_NOTICE as i64,
            &format!(
                "option \"{opt}\" of sift_table \"{rname}\" is an option of Format 1 that Format 2.0 ignores"
            ),
            None,
            Some("It is kept so that scripts written for pg_sift 5.1 run; take it out of them."),
        )
    }
}
pub fn log_option(name: *mut c_void, value: *mut c_void, relid: u64) -> Result<(), SiftError> {
    unsafe {
        let k = cstr_str(name.cast());
        let v = cstr_str(value.cast());
        let lbl = cstr_str(sift_rel_label(relid as u32));
        emit_pg_msg(
            PG_LOG as i64,
            &format!(
                "ignoring the option \"{k}\" = \"{v}\" of table {lbl} in sift.table_option_values"
            ),
            None,
            None,
        )
    }
}
pub fn missing_options() -> Result<(), SiftError> {
    Err(raise_pg_err(
        TABLE_ERR_UNDEFINED_TABLE,
        "sift.table_option_values does not exist",
        None,
        Some("Run ALTER EXTENSION pg_sift UPDATE."),
    ))
}
#[derive(Debug, Default)]
pub struct ParseBool {
    pub valid: u64,
    pub value: u64,
}
pub fn parse_bool(input: *mut c_void) -> Result<ParseBool, SiftError> {
    unsafe {
        let mut output: ParseBool = Default::default();
        let s = cstr_str(input.cast());
        if let Some(b) = parse_bool_pg(s) {
            output.value = u64::from(b);
            output.valid = 1;
        } else {
            output.valid = 0;
        }
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct ParseFloat {
    pub valid: u64,
    pub bits: u64,
}
pub fn parse_float(input: *mut c_void) -> Result<ParseFloat, SiftError> {
    unsafe {
        let mut output: ParseFloat = Default::default();
        let s = cstr_str(input.cast()).trim();
        if let Ok(d) = s.parse::<f64>() {
            if d.is_finite() {
                output.bits = d.to_bits();
                output.valid = 1;
                return Ok(output);
            }
        }
        output.valid = 0;
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct TblAttribute {
    pub number: i64,
    pub attr: *mut c_void,
    pub typid: u64,
    pub usable: u64,
    pub property: u64,
}
pub fn attribute(
    input_number: i64,
    relation: *mut c_void,
    name: *mut c_void,
    by_name: bool,
) -> Result<TblAttribute, SiftError> {
    unsafe {
        let mut output: TblAttribute = Default::default();
        let rel = relation;
        let d: *const c_void = rd_at(rel, pg_layout().relation_desc);
        let relid = u64::from(rd_at::<u32>(rel, pg_layout().relation_id));
        let att = if by_name {
            match crate::f2::pg::attnum(name, relid as u32).map(|value| value as u64) {
                Ok(v) => v as i16,
                Err(e) => return Err(e),
            }
        } else {
            input_number as i16
        };
        if att > 0 {
            let fa = sys::pg_tupdesc_full_attr(d.cast(), (att - 1) as usize);
            let dropped = sys::pg_att_isdropped(fa);
            let gen_ch = rd_at::<u8>(fa, pg_layout().att_generated);
            let virt = gen_ch == b'v';
            let byval = sys::pg_att_byval(fa);
            let typid = sys::pg_att_type(fa);
            output.number = i64::from(att);
            output.attr = fa.cast_mut().cast();
            output.usable = u64::from(!dropped && !virt);
            output.property = u64::from(if by_name { virt } else { byval });
            output.typid = u64::from(typid);
        } else {
            output.number = i64::from(att);
            output.attr = ptr::null_mut();
            output.usable = 0;
            output.property = 0;
            output.typid = 0;
        }
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct Locator {
    pub tablespace: u64,
    pub database: u64,
    pub number: u64,
}
pub fn locator(relation: *mut c_void) -> Result<Locator, SiftError> {
    unsafe {
        let mut output: Locator = Default::default();
        let rel = relation;
        output.tablespace = u64::from(rd_at::<u32>(rel, pg_layout().relation_spc));
        output.database = u64::from(rd_at::<u32>(rel, pg_layout().relation_db));
        output.number = u64::from(rd_at::<u32>(rel, pg_layout().relation_number));
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct DeleteItemMeta {
    pub tid: u64,
    pub known: bool,
    pub freespace: i32,
}
pub fn delete_item_meta(index: i64, state: *mut c_void) -> Result<DeleteItemMeta, SiftError> {
    unsafe {
        let deltids: *const u8 = rd_at(state, pg_layout().del_tids);
        let d_p = deltids.add((index as usize) * pg_layout().size_tm_indexdelete);
        let tid = rd_at::<CItemPointerData>(d_p, pg_layout().del_tid);
        let id = rd_at::<u16>(d_p, pg_layout().del_id) as usize;
        let status: *const u8 = rd_at(state, pg_layout().del_status);
        let st_p = status.add(id * pg_layout().size_tm_indexstatus);
        Ok(DeleteItemMeta {
            tid: ((u64::from(tid.block())) << 16) | u64::from(tid.ip_posid),
            known: rd_at::<bool>(st_p, pg_layout().status_known),
            freespace: i32::from(rd_at::<u16>(st_p, pg_layout().status_space)),
        })
    }
}
#[derive(Debug, Default)]
pub struct MarkDeleted {
    pub newer: u64,
    pub known: u64,
}
pub fn mark_deleted(
    index: i64,
    state: *mut c_void,
    dead: u64,
    input_xmax: u64,
    current: u64,
) -> Result<MarkDeleted, SiftError> {
    unsafe {
        let mut output: MarkDeleted = Default::default();
        let ds = state;
        let deltids: *const u8 = rd_at(ds, pg_layout().del_tids);
        let id = rd_at::<u16>(
            deltids.add((index as usize) * pg_layout().size_tm_indexdelete),
            pg_layout().del_id,
        ) as usize;
        let status: *mut u8 = rd_at(ds, pg_layout().del_status);
        let kd_p = status.add(id * pg_layout().size_tm_indexstatus + pg_layout().status_known);
        let kd = (*kd_p != 0) || (dead != 0);
        *kd_p = u8::from(kd);
        let (xmax, cur) = (input_xmax as u32, current as u32);
        output.known = u64::from(kd);
        output.newer = u64::from(cur == 0 || sift_pg_xid_follows(xmax, cur));
        Ok(output)
    }
}
pub fn set_delete_count(count: i64, state: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        wr_at::<c_int>(state, pg_layout().del_count, count as i32);
        Ok(())
    }
}
#[derive(Debug, Default)]
pub struct PageMeta {
    pub data: *mut c_void,
    pub is_new: u64,
    pub kind: u64,
    pub generation: u64,
    pub used: u64,
}
pub fn page_meta(page: *mut c_void) -> Result<PageMeta, SiftError> {
    unsafe {
        let mut output: PageMeta = Default::default();
        let pg = page;
        let pd_upper: u16 = rd_at(pg, pg_layout().page_upper);
        let is_new = pd_upper == 0;
        if !is_new {
            let pd_lower: u16 = rd_at(pg, pg_layout().page_lower);
            output.kind = u64::from(rd_at::<u16>(pg, BLCKSZ - 16));
            output.generation = rd_at::<u64>(pg, BLCKSZ - 8);
            output.used = u64::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
            output.data = ptr_at(pg, SIFT_PAGE_DATA_OFFSET);
        }
        output.is_new = u64::from(is_new);
        Ok(output)
    }
}
pub fn set_page_used(page: *mut c_void, used: u64) -> Result<(), SiftError> {
    unsafe {
        wr_at::<u16>(
            page,
            pg_layout().page_lower,
            (SIFT_PAGE_DATA_OFFSET as u16) + (used as u16),
        );
        Ok(())
    }
}
pub fn page_space(page: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let pd_lower: u16 = rd_at(page, pg_layout().page_lower);
        let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
        Ok(u64::from((SIFT_PAGE_PAYLOAD as u32).saturating_sub(used)))
    }
}
#[derive(Debug, Default)]
pub struct WbufHeader {
    pub pages: *mut c_void,
    pub base: u64,
    pub capacity: u64,
    pub count: u64,
    pub tail: u64,
}
pub fn wbuf_header(page: *mut c_void) -> Result<WbufHeader, SiftError> {
    unsafe {
        let mut output: WbufHeader = Default::default();
        let hp = page;
        output.base = rd_at::<u64>(hp, TBL_WBUF_HDR_PAGE_OFF + 8);
        output.capacity = u64::from(rd_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 16));
        output.count = u64::from(rd_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 20));
        output.tail = u64::from(rd_at::<u32>(hp, 36));
        output.pages = ptr_at(hp, TBL_WBUF_HDR_PAGE_OFF + 24);
        Ok(output)
    }
}
pub fn statement_start() -> Result<(), SiftError> {
    unsafe {
        SetCurrentStatementStartTimestamp();
        Ok(())
    }
}
pub use sift_pg_base::pg::check_interrupts;
pub fn timestamp() -> Result<u64, SiftError> {
    unsafe { Ok(GetCurrentTimestamp() as u64) }
}
pub fn subtransaction() -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(GetCurrentSubTransactionId())) }
}
pub fn register_callbacks(
    register: i64,
    xact: *mut c_void,
    subxact: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_xact_touch();
        if register != 0 {
            let cb1: unsafe extern "C" fn(c_int, *mut c_void) = *(&raw const xact).cast();
            let cb2: unsafe extern "C" fn(c_int, u32, u32, *mut c_void) =
                *(&raw const subxact).cast();
            sift_xact_callback(Some(cb1), ptr::null_mut());
            sift_subxact_callback(Some(cb2), ptr::null_mut());
        }
        Ok(())
    }
}
pub fn maint_busy(worker: i64) -> Result<u64, SiftError> {
    Ok(u64::from(sift_maint_busy(worker as i32)))
}
pub fn rewrite_budget(requested: u64) -> Result<u64, SiftError> {
    Ok(sift_vacuum_rewrite_budget(requested != 0))
}
pub fn rewrite_cap() -> Result<u64, SiftError> {
    Ok(sift_vacuum_rewrite_cap())
}
#[derive(Debug, Default)]
pub struct TupleAttr {
    pub name: *mut c_void,
    pub attr: *mut c_void,
    pub natts: u64,
    pub dropped: u64,
    pub typid: u64,
    pub length: u64,
    pub byval: u64,
}
pub fn tuple_attr(number: i64, desc: *mut c_void) -> Result<TupleAttr, SiftError> {
    unsafe {
        let mut output: TupleAttr = Default::default();
        let d = desc;
        let natts = sys::pg_tupdesc_natts(d.cast());
        let att = sys::pg_tupdesc_full_attr(d.cast(), (number - 1) as usize);
        let dropped = sys::pg_att_isdropped(att);
        let typid = sys::pg_att_type(att);
        output.dropped = u64::from(dropped);
        output.typid = u64::from(typid);
        output.length = i64::from(sys::pg_att_len(att)) as u64;
        output.byval = u64::from(sys::pg_att_byval(att));
        output.name = att.byte_add(pg_layout().att_name).cast_mut().cast();
        output.attr = att.cast_mut().cast();
        output.natts = u64::from(natts as u32);
        Ok(output)
    }
}
pub fn relation_desc(relation: *mut c_void) -> *mut c_void {
    unsafe { rd_at(relation, pg_layout().relation_desc) }
}
pub fn natts(desc: *mut c_void) -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(sys::pg_tupdesc_natts(desc.cast()) as u32)) }
}
pub fn attr_member(number: i64, attrs: *mut c_void) -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(bms_is_member((number as i32) + 7, attrs.cast()))) }
}
pub fn outer_user() -> Result<u64, SiftError> {
    unsafe { Ok(u64::from(GetOuterUserId())) }
}
#[derive(Debug, Default)]
pub struct DdlEvent {
    pub statement: *mut c_void,
    pub relation: *mut c_void,
    pub commands: *mut c_void,
    pub kind: u64,
    pub at_end: u64,
}
pub fn ddl_event(fc: *mut c_void) -> Result<DdlEvent, SiftError> {
    unsafe {
        let mut output: DdlEvent = Default::default();
        let ev = match crate::f2::pg::event_trigger(fc.cast()) {
            Ok(r) => r,
            Err(e) => return Err(e),
        };
        if !ev.ok {
            return Err(raise_pg_err(
                TABLE_ERR_EVENT_TRIGGER_PROTOCOL,
                "not fired by the event trigger manager",
                None,
                None,
            ));
        }
        let st = ev.tree;
        output.statement = st;
        output.at_end = u64::from(cstr_str(ev.event.cast()) == "ddl_command_end");
        let ntag: c_int = rd_at(st, pg_layout().node_tag);
        if ntag == pg_layout().t_altertablestmt {
            output.relation = rd_at(st, pg_layout().alter_relation);
            output.commands = rd_at(st, pg_layout().alter_cmds);
            output.kind = 1;
        } else if ntag == pg_layout().t_renamestmt
            && rd_at::<c_int>(st, pg_layout().rename_type) == pg_layout().object_column
        {
            output.relation = rd_at(st, pg_layout().rename_relation);
            output.kind = 2;
        } else if ntag == pg_layout().t_createtrigstmt {
            output.relation = rd_at(st, pg_layout().trigger_relation);
            let fnm: *const c_void = rd_at(st, pg_layout().trigger_func);
            let len = if fnm.is_null() {
                0
            } else {
                rd_at::<c_int>(fnm, pg_layout().list_length)
            };
            let mut rep = false;
            if len > 0 {
                let elems: *const *const c_void = rd_at(fnm, pg_layout().list_elements);
                let last = *elems.add((len - 1) as usize);
                let sval: *const c_char = rd_at(last, pg_layout().string_value);
                rep = !sval.is_null() && cstr_str(sval) == "repack_trigger";
            }
            output.kind = if rep { 3 } else { 0 };
        } else {
            output.kind = 0;
        }
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct DdlCommand {
    pub partition: *mut c_void,
    pub kind: u64,
}
pub fn ddl_command(command: *mut c_void) -> Result<DdlCommand, SiftError> {
    unsafe {
        let mut output: DdlCommand = Default::default();
        let st: c_int = rd_at(command, pg_layout().cmd_type);
        output.kind = if st == pg_layout().at_addcolumn || st == pg_layout().at_altercolumntype {
            1
        } else if st == pg_layout().at_attachpartition
            || st == pg_layout().at_detachpartition
            || st == pg_layout().at_detachpartitionfinalize
        {
            let def: *const c_void = rd_at(command, pg_layout().cmd_def);
            output.partition = rd_at(def, pg_layout().partition_name);
            2
        } else if st == pg_layout().at_addinherit || st == pg_layout().at_dropinherit {
            3
        } else {
            0
        };
        Ok(output)
    }
}
#[derive(Debug, Default)]
pub struct TableCache {
    pub is_f1: u64,
    pub id: u64,
    pub number: u64,
    pub cached: u64,
}
pub fn table_cache(relation: *mut c_void) -> Result<TableCache, SiftError> {
    unsafe {
        let mut output: TableCache = Default::default();
        let r = relation;
        if let Err(e) = crate::f2::pg::require_table(r.cast()) {
            return Err(e);
        }
        let ops = match crate::f2::pg::format_ops(r.cast()).map(|value| value as u64) {
            Ok(v) => v as usize as *const c_void,
            Err(e) => return Err(e),
        };
        let f1_ops = &raw const sift_tbl_f1_ops;
        if ops != f1_ops {
            output.id = u64::from(rd_at::<u16>(ops, 0));
            output.is_f1 = 0;
            return Ok(output);
        }
        output.id = u64::from(rd_at::<u32>(r, pg_layout().relation_id));
        output.number = u64::from(rd_at::<u32>(r, pg_layout().relation_number));
        let has_c = !rd_at::<*mut c_void>(r, pg_layout().relation_cache).is_null();
        output.cached = u64::from(has_c);
        if !has_c {
            let hdr = match pg_alloc_in(CacheMemoryContext, 8, false) {
                Ok(p) => p,
                Err(e) => return Err(e),
            };
            wr_at(hdr, 0, f1_ops);
            wr_at(r, pg_layout().relation_cache, hdr);
        }
        output.is_f1 = 1;
        Ok(output)
    }
}
pub fn moved_key() -> Result<u64, SiftError> {
    Ok(MOVED_PARTITIONS_KEY)
}
pub fn follow_update(failure: *mut c_void, tid: *mut c_void) -> Result<i64, SiftError> {
    unsafe {
        let output;
        let ctid = rd_at::<CItemPointerData>(failure, pg_layout().failure_ctid);
        if ctid.block() == MOVED_PARTITIONS_BLK && ctid.ip_posid == MOVED_PARTITIONS_OFF {
            output = 1;
        } else if isolation_uses_xact_snapshot() {
            output = 2;
        } else {
            wr_at(tid, 0, ctid);
            wr_at::<bool>(failure, pg_layout().failure_traversed, true);
            output = 0;
        }
        Ok(output)
    }
}
