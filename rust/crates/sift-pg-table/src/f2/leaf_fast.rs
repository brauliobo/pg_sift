//! Fast-path Rust handling for non-throwing queries (`fast_q`) and pure/already-Rust
//! host ops (`fast_op`), eliminating hundreds of lines of C switch boilerplate in
//! `src/host_pg/table_f1_pg.c` and `src/host_pg/table_f1_pg_slots.c`.

use crate::host::sift_maint_busy;
use crate::host::sift_rel_label;
use crate::host::{sift_vacuum_rewrite_budget, sift_vacuum_rewrite_cap};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::{
    GetCurrentSubTransactionId, GetOuterUserId, IsInParallelMode, bms_free, bms_is_member,
};
use sift_pg_base::sys::{self, pg_layout};

use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;

use crate::common::{
    R3_ERR_EVENT_TRIGGER_PROTOCOL, R3_ERR_UNDEFINED_TABLE, cstr_str, pg_alloc_in, raise_pg_err,
    sift_pg_xid_follows, sift_pg_xid_precedes,
};
use crate::f2::leaf::{
    OP_AST, OP_CHECK_REQ, OP_CSTR_TO_TEXT_DATUM, OP_DERIVED, OP_OPT_ATT_INFO, OP_OPT_PARSE,
    OP_OPT_SRF, OP_ROW_INDEX_DEL, OP_ROW_MISC, OP_SLOT_TUP, SiftTblLeafArgs, TransactionIdDidAbort,
    TransactionIdDidCommit, TransactionIdIsCurrentTransactionId, TransactionIdIsInProgress, syscat,
    tbl_call,
};
use crate::host::sift_mem_budget_bytes;
use crate::host::{IsolationUsesXactSnapshot, emit_pg_msg, ptr_at, sift_key_from_tid};
use crate::host::{key_order_check_rs, key_order_notice_rs};
use crate::host::{sift_subxact_callback, sift_xact_callback, sift_xact_touch};
use crate::types::{OP_F1_PG_BUF, OP_F1_PG_TUP, OP_F1_PG_XACT, rd_at, wr_at};
use sift_abi::pg::BLCKSZ;
use sift_pg_base::c_host::sift_host_check_interrupts;
use sift_pg_base::guard::host_try;
use sift_pg_base::pg::externs::UnlockReleaseBuffer;

const MOVED_PARTITIONS_BLK: u32 = 0xFFFF_FFFF;
const MOVED_PARTITIONS_OFF: u16 = 0xFFFD;
const MOVED_PARTITIONS_KEY: u64 =
    ((MOVED_PARTITIONS_BLK as u64) << 16) | (MOVED_PARTITIONS_OFF as u64);
use crate::types::RELPERSISTENCE_TEMP;
use sift_pg_base::abi::consts::{
    BTREE_AM_OID, PG_NOTICE, SIFT_BUDGET_MAINT_MEM, SIFT_PAGE_DATA_OFFSET, TBL_WBUF_HDR_PAGE_OFF,
};
use sift_pg_base::abi::consts_shared::PG_LOG;

unsafe extern "C" {
    static IsBinaryUpgrade: bool;
    static IsUnderPostmaster: bool;
    static TransactionXmin: u32;
    static TopMemoryContext: *mut c_void;
    static CurrentMemoryContext: *mut c_void;
    static max_parallel_maintenance_workers: c_int;
    static sift_dead_rewrite_pct: c_int;
    static sift_async_maintenance: bool;
    static mut sift_vacuum_parallel_workers: c_int;
    static sift_tbl_max_segments: c_int;
    static mut sift_tbl_load_from_copy: bool;
    static mut sift_tbl_coalesce: bool;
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

    pub fn ActiveSnapshotSet() -> bool;
    fn GetOldestMultiXactId() -> u32;
    fn CheckForSerializableConflictOut(rel: *mut c_void, xid: u32, snap: *mut c_void);
    fn SetCurrentStatementStartTimestamp();
    fn GlobalVisCheckRemovableXid(rel: *mut c_void, xid: u32) -> bool;
    static CacheMemoryContext: *mut c_void;
    static sift_tbl_f1_ops: c_void;
    static default_table_access_method: *const c_char;
}
#[allow(unused_imports)]
use sift_pg_base::pg::externs::GetCurrentTimestamp;
#[allow(unused_imports)]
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
    if let Some(v) = crate::f2::tuple_ops::fast_q_ext(op, p0, p1, i0) {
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
                    let ip = CItemPointerData::new(((i0 as u64) >> 16) as u32, (i0 as u64) as u16);
                    wr_at(tmfd, pg_layout().failure_ctid, ip);
                }
                0
            }
            17 => rd_at::<usize>(p0, pg_layout().scan_rel) as u64,
            18 => rd_at::<usize>(p0, pg_layout().scan_snapshot) as u64,
            27 => i64::from(sift_vacuum_parallel_workers) as u64,
            28 => {
                sift_vacuum_parallel_workers = i0 as c_int;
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
                    7 => u64::from(GlobalVisCheckRemovableXid(p0.cast_mut(), arg)),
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
                    2 => u64::from(sift_tbl_load_from_copy),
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
                        sift_tbl_load_from_copy = (i0 >> 8) != 0;
                        0
                    }
                    101 => {
                        sift_tbl_coalesce = (i0 >> 8) != 0;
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
            210 => sift_key_from_tid(p0.cast::<u8>().add(pg_layout().heap_self).cast()),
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
                CheckForSerializableConflictOut(p0.cast_mut(), i0 as u32, p1.cast_mut());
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

pub fn fast_op(op: u32, a: &mut SiftTblLeafArgs) -> Option<Result<(), SiftError>> {
    if let Some(res) = crate::host::direct_stor_op(op, a) {
        return Some(res);
    }
    if let Some(res) = crate::f2::tuple_ops::fast_op_ext(op, a) {
        return Some(res);
    }
    unsafe {
        match op {
            OP_AST => match a.i[0] {
                0 => {
                    let n = a.p[0];
                    let objects: *mut c_void = rd_at(n, pg_layout().drop_objects);
                    let rtype: c_int = rd_at(n, pg_layout().drop_type);
                    let behav: c_int = rd_at(n, pg_layout().drop_behavior);
                    let conc: bool = rd_at(n, pg_layout().drop_concurrent);
                    let len = if objects.is_null() {
                        0
                    } else {
                        rd_at::<c_int>(objects, pg_layout().list_length)
                    };
                    a.u[1] = u64::from(conc);
                    a.p[0] = objects;
                    a.u[0] = u64::from(
                        rtype == pg_layout().object_index
                            && (!conc || (behav == pg_layout().drop_restrict && len == 1)),
                    );
                    Some(Ok(()))
                }
                1 => {
                    a.u[0] = rd_at::<usize>(a.p[0], pg_layout().alter_cmds) as u64;
                    Some(Ok(()))
                }
                2 => {
                    let n = a.p[0];
                    let st: c_int = rd_at(n, pg_layout().cmd_type);
                    let nm: *const c_char = rd_at(n, pg_layout().cmd_name);
                    let def: *mut c_void = rd_at(n, pg_layout().cmd_def);
                    let eff = if !nm.is_null() {
                        nm
                    } else {
                        default_table_access_method
                    };
                    a.u[1] = u64::from(
                        st == pg_layout().at_setaccessmethod && cstr_str(eff) == "sift_table",
                    );
                    a.p[0] = def;
                    a.p[1] = nm.cast_mut().cast();
                    a.p[2] = if st == pg_layout().at_attachpartition {
                        rd_at(def, pg_layout().partition_name)
                    } else {
                        ptr::null_mut()
                    };
                    let layout = pg_layout();
                    a.u[0] = [
                        layout.at_addcolumn,
                        layout.at_dropcolumn,
                        layout.at_altercolumntype,
                        layout.at_dropnotnull,
                        layout.at_dropconstraint,
                        layout.at_setreloptions,
                        layout.at_resetreloptions,
                        layout.at_setaccessmethod,
                        layout.at_attachpartition,
                    ]
                    .iter()
                    .position(|&kind| kind == st)
                    .map_or(0, |i| i as u64 + 1);
                    Some(Ok(()))
                }
                4 => {
                    let n = a.p[0];
                    let rel: *mut c_void = rd_at(n, pg_layout().index_relation);
                    let am: *const c_char = rd_at(n, pg_layout().index_method);
                    let brin = !am.is_null() && cstr_str(am) == "brin";
                    a.p[0] = rel;
                    a.p[1] = rd_at(rel, pg_layout().range_name);
                    a.u[2] = u64::from(rd_at::<bool>(rel, pg_layout().range_inh));
                    a.u[1] = if brin {
                        match syscat(29, &[rel], &[], 0, 0) {
                            Ok(v) => v,
                            Err(e) => return Some(Err(e)),
                        }
                    } else {
                        0
                    };
                    a.u[0] = u64::from(brin);
                    Some(Ok(()))
                }
                5 => {
                    let n = a.p[0];
                    let rel: *mut c_void = rd_at(n, pg_layout().alter_relation);
                    let cmds: *mut c_void = rd_at(n, pg_layout().alter_cmds);
                    let is_tbl =
                        rd_at::<c_int>(n, pg_layout().alter_type) == pg_layout().object_table;
                    let lock = if is_tbl {
                        match tbl_call(OP_AST, &[n], &[], &[17]) {
                            Ok(r) => r.u[0] as i64,
                            Err(e) => return Some(Err(e)),
                        }
                    } else {
                        8
                    };
                    a.u[1] = u64::from(rd_at::<bool>(rel, pg_layout().range_inh));
                    a.p[0] = rel;
                    a.p[1] = rd_at(rel, pg_layout().range_name);
                    a.p[2] = cmds;
                    a.i[0] = lock;
                    a.u[0] = u64::from(is_tbl);
                    Some(Ok(()))
                }
                6 => {
                    let n = a.p[0];
                    let rel: *mut c_void = rd_at(n, pg_layout().schema_relation);
                    a.u[1] = u64::from(!rel.is_null() && rd_at::<bool>(rel, pg_layout().range_inh));
                    a.p[0] = rel;
                    a.u[0] = u64::from(
                        rd_at::<c_int>(n, pg_layout().schema_type) == pg_layout().object_table,
                    );
                    Some(Ok(()))
                }
                7 => {
                    let n = a.p[0];
                    a.p[0] = rd_at(n, pg_layout().reindex_params);
                    a.u[1] = u64::from(
                        rd_at::<c_int>(n, pg_layout().reindex_kind)
                            != pg_layout().reindex_object_index,
                    );
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                8 => {
                    let n = a.p[0];
                    let conc: bool = rd_at(n, pg_layout().drop_concurrent);
                    a.u[1] = u64::from(!conc);
                    a.u[0] = u64::from(
                        conc && rd_at::<c_int>(n, pg_layout().drop_type)
                            == pg_layout().object_index,
                    );
                    Some(Ok(()))
                }
                9 => {
                    a.u[0] = rd_at::<usize>(a.p[0], pg_layout().vacuum_options) as u64;
                    Some(Ok(()))
                }
                10 => {
                    a.u[0] = u64::from(
                        rd_at::<c_int>(a.p[0], pg_layout().discard_target)
                            == pg_layout().discard_all,
                    );
                    Some(Ok(()))
                }
                12 => {
                    let pb: *mut c_void = rd_at(a.p[0], pg_layout().create_bound);
                    a.u[0] = if pb.is_null() {
                        0
                    } else {
                        rd_at::<usize>(a.p[0], pg_layout().create_relation) as u64
                    };
                    Some(Ok(()))
                }
                15 => {
                    a.u[0] = rd_at::<usize>(a.p[0], pg_layout().def_name) as u64;
                    Some(Ok(()))
                }
                18 => {
                    a.u[0] = rd_at::<usize>(a.p[0], pg_layout().alter_relation) as u64;
                    Some(Ok(()))
                }
                19 => {
                    let n = a.p[0];
                    if rd_at::<c_int>(n, pg_layout().rename_type) != pg_layout().object_index {
                        a.u[0] = 0;
                        return Some(Ok(()));
                    }
                    let rel: *mut c_void = rd_at(n, pg_layout().rename_relation);
                    Some(syscat(29, &[rel], &[], 0, 0).map(|v| {
                        a.u[0] = v;
                    }))
                }
                20 => {
                    let n = a.p[0];
                    let rel: *mut c_void = rd_at(n, pg_layout().index_relation);
                    let am: *mut c_void = rd_at(n, pg_layout().index_method);
                    let conc = rd_at::<bool>(n, pg_layout().index_stmt_concurrent);
                    let inh = rd_at::<bool>(rel, pg_layout().range_inh);
                    Some(syscat(11, &[am], &[], 0, 0).map(|oid| {
                        a.u[1] = oid;
                        a.u[0] = (if conc { 4 } else { 0 }) | (if inh { 8 } else { 0 });
                    }))
                }
                _ => None,
            },
            OP_SLOT_TUP => match a.i[0] {
                2 => {
                    let att_p = sys::pg_tupdesc_full_attr(a.p[0].cast(), a.i[1] as usize);
                    let attlen: i16 = sys::pg_att_len(att_p);
                    let p = a.u[0] as usize as *const u8;
                    a.u[0] = u64::from(attlen == -1 && !p.is_null() && *p == 0x01);
                    Some(Ok(()))
                }
                7 => {
                    a.u[0] = u64::from(bms_is_member((a.i[1] as c_int) + 8, a.p[0]));
                    Some(Ok(()))
                }
                8 => {
                    bms_free(a.p[0]);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_DERIVED => match a.i[0] {
                14 => Some(key_order_check_rs(a.p[0], a.p[1].cast()).map(|p| {
                    a.u[0] = p as usize as u64;
                })),
                15 => Some(key_order_notice_rs(a.p[0], a.p[1].cast()).map(|()| {
                    a.u[0] = 0;
                })),
                _ => None,
            },
            OP_CHECK_REQ => match a.i[0] {
                5 => {
                    let opt = cstr_str(a.p[1].cast());
                    let rname = cstr_str(
                        rd_at::<*const u8>(a.p[0], pg_layout().relation_class)
                            .add(pg_layout().class_name)
                            .cast(),
                    );
                    Some(emit_pg_msg(
                        PG_NOTICE as i64,
                        &format!(
                            "option \"{opt}\" of sift_table \"{rname}\" is an option of Format 1 that Format 2.0 ignores"
                        ),
                        None,
                        Some(
                            "It is kept so that scripts written for pg_sift 5.1 run; take it out of them.",
                        ),
                    ))
                }
                6 => {
                    let k = cstr_str(a.p[0].cast());
                    let v = cstr_str(a.p[1].cast());
                    let lbl = cstr_str(sift_rel_label(a.u[0] as u32));
                    Some(emit_pg_msg(
                        PG_LOG as i64,
                        &format!(
                            "ignoring the option \"{k}\" = \"{v}\" of table {lbl} in sift.table_option_values"
                        ),
                        None,
                        None,
                    ))
                }
                7 => Some(Err(raise_pg_err(
                    R3_ERR_UNDEFINED_TABLE,
                    "sift.table_option_values does not exist",
                    None,
                    Some("Run ALTER EXTENSION pg_sift UPDATE."),
                ))),
                _ => None,
            },
            OP_OPT_PARSE => match a.i[0] {
                0 => {
                    let s = cstr_str(a.p[0].cast());
                    if let Some(b) = parse_bool_pg(s) {
                        a.u[1] = u64::from(b);
                        a.u[0] = 1;
                    } else {
                        a.u[0] = 0;
                    }
                    Some(Ok(()))
                }
                2 => {
                    let s = cstr_str(a.p[0].cast()).trim();
                    if let Ok(d) = s.parse::<f64>() {
                        if d.is_finite() {
                            a.u[1] = d.to_bits();
                            a.u[0] = 1;
                            return Some(Ok(()));
                        }
                    }
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_OPT_ATT_INFO if a.i[0] <= 1 => {
                let rel = a.p[0];
                let d: *const c_void = rd_at(rel, pg_layout().relation_desc);
                let relid = u64::from(rd_at::<u32>(rel, pg_layout().relation_id));
                let mode = a.i[0];
                let att = if mode == 0 {
                    match syscat(16, &[a.p[1]], &[relid], 0, 0) {
                        Ok(v) => v as i16,
                        Err(e) => return Some(Err(e)),
                    }
                } else {
                    a.i[1] as i16
                };
                if att > 0 {
                    let fa = sys::pg_tupdesc_full_attr(d.cast(), (att - 1) as usize);
                    let dropped = sys::pg_att_isdropped(fa);
                    let gen_ch = rd_at::<u8>(fa.cast(), pg_layout().att_generated);
                    let virt = gen_ch == b'v';
                    let byval = sys::pg_att_byval(fa);
                    let typid = sys::pg_att_type(fa);
                    a.i[0] = i64::from(att);
                    a.p[0] = fa.cast_mut().cast();
                    a.u[1] = u64::from(!dropped && !virt);
                    a.u[2] = u64::from(if mode == 0 { virt } else { byval });
                    a.u[0] = u64::from(typid);
                } else {
                    a.i[0] = i64::from(att);
                    a.p[0] = ptr::null_mut();
                    a.u[1] = 0;
                    a.u[2] = 0;
                    a.u[0] = 0;
                }
                Some(Ok(()))
            }
            OP_OPT_SRF => match a.i[0] {
                4 => {
                    let st = a.p[0];
                    a.p[0] = rd_at(st, crate::types::CXT);
                    a.u[0] = u64::from(rd_at::<u32>(st, crate::types::RELID));
                    Some(Ok(()))
                }
                5 => {
                    wr_at(a.p[0], crate::types::OPTS, a.p[1]);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_ROW_MISC if a.i[0] == 2 => {
                let rel = a.p[0];
                a.u[0] = u64::from(rd_at::<u32>(rel, pg_layout().relation_spc));
                a.u[1] = u64::from(rd_at::<u32>(rel, pg_layout().relation_db));
                a.u[2] = u64::from(rd_at::<u32>(rel, pg_layout().relation_number));
                Some(Ok(()))
            }
            OP_ROW_INDEX_DEL => match a.i[0] {
                1 => {
                    let deltids: *const u8 = rd_at(a.p[0], pg_layout().del_tids);
                    let tid = rd_at::<CItemPointerData>(
                        deltids
                            .add((a.i[1] as usize) * pg_layout().size_tm_indexdelete)
                            .cast(),
                        pg_layout().del_tid,
                    );
                    a.u[0] = ((u64::from(tid.block())) << 16) | u64::from(tid.ip_posid);
                    Some(Ok(()))
                }
                2 => {
                    let ds = a.p[0];
                    let deltids: *const u8 = rd_at(ds, pg_layout().del_tids);
                    let id = rd_at::<u16>(
                        deltids
                            .add((a.i[1] as usize) * pg_layout().size_tm_indexdelete)
                            .cast(),
                        pg_layout().del_id,
                    ) as usize;
                    let status: *mut u8 = rd_at(ds, pg_layout().del_status);
                    let kd_p =
                        status.add(id * pg_layout().size_tm_indexstatus + pg_layout().status_known);
                    let kd = (*kd_p != 0) || (a.u[0] != 0);
                    *kd_p = u8::from(kd);
                    let xmax = a.u[1] as u32;
                    let cur = a.u[2] as u32;
                    a.u[1] = u64::from(kd);
                    a.u[0] = u64::from(cur == 0 || sift_pg_xid_follows(xmax, cur));
                    Some(Ok(()))
                }
                3 => {
                    wr_at::<c_int>(a.p[0], pg_layout().del_count, a.i[1] as c_int);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_F1_PG_BUF => match a.i[0] {
                3 => {
                    UnlockReleaseBuffer(a.i[1] as c_int);
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                6 => {
                    let pg = a.p[0];
                    let pd_upper: u16 = rd_at(pg, pg_layout().page_upper);
                    let is_new = pd_upper == 0;
                    if !is_new {
                        let pd_lower: u16 = rd_at(pg, pg_layout().page_lower);
                        a.u[1] = u64::from(rd_at::<u16>(pg, BLCKSZ - 16));
                        a.u[2] = rd_at::<u64>(pg, BLCKSZ - 8);
                        a.u[3] = u64::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
                        a.p[0] = ptr_at(pg, SIFT_PAGE_DATA_OFFSET);
                    }
                    a.u[0] = u64::from(is_new);
                    Some(Ok(()))
                }
                7 => {
                    wr_at::<u16>(
                        a.p[0],
                        pg_layout().page_lower,
                        (SIFT_PAGE_DATA_OFFSET as u16) + (a.u[0] as u16),
                    );
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                16 => {
                    let pd_lower: u16 = rd_at(a.p[0], pg_layout().page_lower);
                    let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_DATA_OFFSET as u16));
                    a.u[0] = u64::from((SIFT_PAGE_PAYLOAD as u32).saturating_sub(used));
                    Some(Ok(()))
                }
                17 => {
                    let hp = a.p[0];
                    a.u[0] = rd_at::<u64>(hp, TBL_WBUF_HDR_PAGE_OFF + 8);
                    a.u[1] = u64::from(rd_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 16));
                    a.u[2] = u64::from(rd_at::<u32>(hp, TBL_WBUF_HDR_PAGE_OFF + 20));
                    a.u[3] = u64::from(rd_at::<u32>(hp, 36));
                    a.p[0] = ptr_at(hp, TBL_WBUF_HDR_PAGE_OFF + 24);
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_F1_PG_XACT => match a.i[0] {
                15 => {
                    SetCurrentStatementStartTimestamp();
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                24 => Some(host_try(|eb| sift_host_check_interrupts(eb))),
                26 => {
                    a.u[0] = GetCurrentTimestamp() as u64;
                    Some(Ok(()))
                }
                30 => {
                    a.u[0] = u64::from(GetCurrentSubTransactionId());
                    Some(Ok(()))
                }
                43 => {
                    sift_xact_touch();
                    if a.i[1] != 0 {
                        let cb1: unsafe extern "C" fn(c_int, *mut c_void) =
                            *(&raw const a.p[0]).cast();
                        let cb2: unsafe extern "C" fn(c_int, u32, u32, *mut c_void) =
                            *(&raw const a.p[1]).cast();
                        sift_xact_callback(Some(cb1), ptr::null_mut());
                        sift_subxact_callback(Some(cb2), ptr::null_mut());
                    }
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                47 => {
                    a.u[0] = u64::from(sift_maint_busy(a.i[1] as c_int));
                    Some(Ok(()))
                }
                48 => {
                    a.u[0] = sift_vacuum_rewrite_budget(a.u[0] != 0);
                    Some(Ok(()))
                }
                49 => {
                    a.u[0] = sift_vacuum_rewrite_cap();
                    Some(Ok(()))
                }
                _ => None,
            },
            OP_F1_PG_TUP => match a.i[0] {
                13 => {
                    let d = a.p[0];
                    let natts = sys::pg_tupdesc_natts(d.cast());
                    let att = sys::pg_tupdesc_full_attr(d.cast(), (a.i[1] - 1) as usize);
                    let dropped = sys::pg_att_isdropped(att);
                    let typid = sys::pg_att_type(att);
                    let base = if dropped || typid == 0 {
                        0
                    } else {
                        match tbl_call(OP_F1_PG_TUP, &[], &[u64::from(typid)], &[22, 1]) {
                            Ok(r) => r.u[0],
                            Err(e) => return Some(Err(e)),
                        }
                    };
                    a.u[1] = u64::from(dropped);
                    a.u[2] = u64::from(typid);
                    a.u[3] = i64::from(sys::pg_att_len(att)) as u64;
                    a.u[4] = u64::from(sys::pg_att_byval(att));
                    a.p[0] = att.byte_add(pg_layout().att_name).cast_mut().cast();
                    a.p[1] = att.cast_mut().cast();
                    a.u[5] = base;
                    a.u[0] = u64::from(natts as u32);
                    Some(Ok(()))
                }
                19 => {
                    a.u[0] = rd_at::<usize>(a.p[0], pg_layout().relation_desc) as u64;
                    Some(Ok(()))
                }
                20 => {
                    a.u[0] = u64::from(sys::pg_tupdesc_natts(a.p[0].cast()) as u32);
                    Some(Ok(()))
                }
                21 => {
                    a.u[0] = u64::from(bms_is_member((a.i[1] as c_int) + 7, a.p[0]));
                    Some(Ok(()))
                }
                23 => {
                    a.u[0] = u64::from(GetOuterUserId());
                    Some(Ok(()))
                }
                29 => {
                    let ev = match tbl_call(OP_AST, &[a.p[0]], &[], &[16]) {
                        Ok(r) => r,
                        Err(e) => return Some(Err(e)),
                    };
                    if ev.u[0] == 0 {
                        return Some(Err(raise_pg_err(
                            R3_ERR_EVENT_TRIGGER_PROTOCOL,
                            "not fired by the event trigger manager",
                            None,
                            None,
                        )));
                    }
                    let st = ev.p[0];
                    a.p[0] = st;
                    a.u[1] = u64::from(cstr_str(ev.p[1].cast()) == "ddl_command_end");
                    let ntag: c_int = rd_at(st, pg_layout().node_tag);
                    if ntag == pg_layout().t_altertablestmt {
                        a.p[1] = rd_at(st, pg_layout().alter_relation);
                        a.p[2] = rd_at(st, pg_layout().alter_cmds);
                        a.u[0] = 1;
                    } else if ntag == pg_layout().t_renamestmt
                        && rd_at::<c_int>(st, pg_layout().rename_type) == pg_layout().object_column
                    {
                        a.p[1] = rd_at(st, pg_layout().rename_relation);
                        a.u[0] = 2;
                    } else if ntag == pg_layout().t_createtrigstmt {
                        a.p[1] = rd_at(st, pg_layout().trigger_relation);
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
                        a.u[0] = if rep { 3 } else { 0 };
                    } else {
                        a.u[0] = 0;
                    }
                    Some(Ok(()))
                }
                30 => {
                    let st: c_int = rd_at(a.p[0], pg_layout().cmd_type);
                    a.u[0] = if st == pg_layout().at_addcolumn
                        || st == pg_layout().at_altercolumntype
                    {
                        1
                    } else if st == pg_layout().at_attachpartition
                        || st == pg_layout().at_detachpartition
                        || st == pg_layout().at_detachpartitionfinalize
                    {
                        let def: *const c_void = rd_at(a.p[0], pg_layout().cmd_def);
                        a.p[0] = rd_at(def, pg_layout().partition_name);
                        2
                    } else if st == pg_layout().at_addinherit || st == pg_layout().at_dropinherit {
                        3
                    } else {
                        0
                    };
                    Some(Ok(()))
                }
                33 => {
                    let r = a.p[0];
                    if let Err(e) = tbl_call(OP_CHECK_REQ, &[r], &[], &[2]) {
                        return Some(Err(e));
                    }
                    let ops = match syscat(22, &[r], &[], 0, 0) {
                        Ok(v) => v as usize as *const c_void,
                        Err(e) => return Some(Err(e)),
                    };
                    let f1_ops = &raw const sift_tbl_f1_ops;
                    if ops != f1_ops {
                        a.u[1] = u64::from(rd_at::<u16>(ops, 0));
                        a.u[0] = 0;
                        return Some(Ok(()));
                    }
                    a.u[1] = u64::from(rd_at::<u32>(r, pg_layout().relation_id));
                    a.u[2] = u64::from(rd_at::<u32>(r, pg_layout().relation_number));
                    let has_c = !rd_at::<*mut c_void>(r, pg_layout().relation_cache).is_null();
                    a.u[3] = u64::from(has_c);
                    if !has_c {
                        let hdr = match pg_alloc_in(CacheMemoryContext.cast(), 8, false) {
                            Ok(p) => p,
                            Err(e) => return Some(Err(e)),
                        };
                        wr_at(hdr, 0, f1_ops);
                        wr_at(r, pg_layout().relation_cache, hdr);
                    }
                    a.u[0] = 1;
                    Some(Ok(()))
                }
                34 => {
                    a.u[0] = MOVED_PARTITIONS_KEY;
                    Some(Ok(()))
                }
                37 => {
                    let ctid = rd_at::<CItemPointerData>(a.p[0], pg_layout().failure_ctid);
                    if ctid.block() == MOVED_PARTITIONS_BLK && ctid.ip_posid == MOVED_PARTITIONS_OFF
                    {
                        a.i[0] = 1;
                    } else if IsolationUsesXactSnapshot() {
                        a.i[0] = 2;
                    } else {
                        wr_at(a.p[1], 0, ctid);
                        wr_at::<bool>(a.p[0], pg_layout().failure_traversed, true);
                        a.i[0] = 0;
                    }
                    a.u[0] = 0;
                    Some(Ok(()))
                }
                41 => Some(
                    tbl_call(OP_CSTR_TO_TEXT_DATUM, &[a.p[0]], &[], &[]).map(|r| {
                        a.u[0] = r.u[0];
                    }),
                ),
                _ => None,
            },
            _ => None,
        }
    }
}
