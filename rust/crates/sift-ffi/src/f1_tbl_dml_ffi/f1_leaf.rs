//! Format 1 table PG leaf op/query constants (`200..399`) and shared C-ABI
//! structs used across `f1_am_slot`, `f1_core_ops`, `f1_aux_bulk`, `f1_gscan_exec`,
//! `f1_reader_exec`, `f1_scan_exec`, `f1_seg_layout`, `f1_load_exec`, `f1_vac_exec`.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::ffi::CItemPointerData;
pub(crate) use sift_abi::format::{SIFT_OFFMASK_WORDS, SIFT_SEG_IMMUTABLE};
pub(crate) use sift_abi::pg::BLCKSZ;

pub(crate) const SIFT_SB_PAGES: u32 = 256;
pub(crate) const SIFT_TBL_VBLOCKS_SB: u32 = SIFT_SB_PAGES;
pub(crate) const SIFT_TBL_MAX_OFF: u32 = 291;
pub(crate) const SIFT_TBL_MAX_WBUF_PAGES: usize = 1024;
pub(crate) const SIFT_PAGEMASK_WORDS: usize = 4;
pub(crate) const SIFT_DIR_POLICY_MAX: c_int = 1024;
pub(crate) const SIFT_DIR_FLAT_MAX: c_int = 128;
pub(crate) const SIFT_COL_MAX_COLS: usize = 128;
pub(crate) const SIFT_COL_UNIT_MAX_ROWS: usize = 74496;
pub(crate) const SIFT_COL_IDXPAD: usize = 16;
pub(crate) const SIFT_TBL_KEY_MAX: usize = 8;
pub(crate) const SIFT_TBL_KEY_DECAY_PCT: f64 = 5.0;
pub(crate) const SIFT_TBL_FETCH_SCANS: usize = 256;
pub(crate) const SIFT_TBL_SETTLE_STEPS: c_int = 4;
pub(crate) const SIFT_TBL_ROOM_STEPS: c_int = 16;
pub(crate) const SIFT_TBL_WBUF_MIN_KB: c_int = 2048;
pub(crate) const SIFT_TBL_LOOKUP_PCT: c_int = 25;
pub(crate) const SIFT_TBL_META_FLAG: u32 = 0x0002_0000;
pub(crate) const SIFT_TBL_WBUF_MAGIC: u32 = 0x444C_5441;
pub(crate) const SIFT_TBL_SEG_WBUF: u32 = 256;
pub(crate) const SIFT_TBL_SEG_TOMB: u32 = 512;
pub(crate) const SIFT_SEG_WBUF_OPEN: u32 = 2;
pub(crate) const SIFT_SEG_WBUF_SEALED: u32 = 3;
pub(crate) const SIFT_SEG_DIRTY: u32 = 0x0001;
pub(crate) const SIFT_SEG_VERS: u32 = 1024;
pub(crate) const SIFT_SEG_SCOPE: u32 = 0x0008;
pub(crate) const SIFT_COL_FORMAT_VERS: u32 = 4;
pub(crate) const SIFT_COL_FORMAT_KINDS: u32 = 6;
pub(crate) const SIFT_COL_FORMAT_WIDE_ROWS: u32 = 11;
pub(crate) const SIFT_TBL_PAGE_SEALED: u16 = 0x0001;
pub(crate) const SIFT_TBL_PAGE_OVFDATA: u16 = 0x0100;
pub(crate) const SIFT_TBL_PAGE_TAIL: u16 = 0x0200;
pub(crate) const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub(crate) const SIFT_TBL_REC_SPEC: u16 = 0x0002;
pub(crate) const SIFT_TBL_REC_OVF: u16 = 0x0004;
pub(crate) const SIFT_PT_WBUFHEADER: u16 = 6;
pub(crate) const SIFT_PT_WBUFDATA: u16 = 7;
pub(crate) const SIFT_TBL_OPT_WRITE_BUFFER_LIMIT: usize = 0;
pub(crate) const SIFT_TBL_OPT_WIDE_ROWS: usize = 1;
pub(crate) const SIFT_TBL_OPT_INLINE_PROMOTE: usize = 2;
pub(crate) const SIFT_TBL_OPT_ASYNC_PROMOTE: usize = 3;
pub(crate) const SIFT_TBL_OPT_BACKPRESSURE: usize = 4;
pub(crate) const SIFT_TBL_OPT_HOT_UPDATE: usize = 5;
pub(crate) const SIFT_TBL_OPT_BULK_GROUPS: usize = 6;
pub(crate) const SIFT_TBL_OPT_DICT_LOOKUP: usize = 7;
pub(crate) const SIFT_TBL_OPT_KEY_TABLE: usize = 8;
pub(crate) const SIFT_TBL_OPT_COMPRESSION: usize = 9;
pub(crate) const SIFT_TBL_OPT_DEAD_REWRITE_PCT: usize = 10;
pub(crate) const SIFT_TBL_OPT_AUTO_DEFRAG: usize = 11;
pub(crate) const SIFT_TBL_OPT_AUTO_DEFRAG_FREE_PCT: usize = 12;
pub(crate) const SIFT_TBL_OPT_AUTO_DEFRAG_BUDGET: usize = 13;
pub(crate) const SIFT_TBL_OPT_AUTO_DEFRAG_COALESCE: usize = 14;
pub(crate) const SIFT_TBL_OPT_AUTO_DEFRAG_INDEXES: usize = 15;
pub(crate) const SIFT_TBL_OPT_KEY_ORDER: usize = 16;
pub(crate) const LOAD_SBS: c_int = 8;
pub(crate) const LOAD_RING_UNITS: c_int = 4;
pub(crate) const LOAD_RING_ROOM: c_int = 32;
pub(crate) const LOAD_MAX_GROUPS: usize = 4;
pub(crate) const LOAD_MAX_UNITS: usize = (LOAD_SBS as usize) * LOAD_MAX_GROUPS;
pub(crate) const LOAD_SB_ROWS: u64 = (SIFT_TBL_VBLOCKS_SB as u64) * (SIFT_TBL_MAX_OFF as u64);
pub(crate) const LOAD_PARALLEL_BYTES: usize = 16 << 20;
pub(crate) const LOAD_PUBLISH: c_int = 8;
pub(crate) const VACUUM_CLOSE_PAGES: u32 = 8;
pub(crate) const DEFRAG_RELOCATE_BYTES: u64 = 32 << 20;
pub(crate) const DEFRAG_TRIES: c_int = 20;
pub(crate) const DEFRAG_IDLE_TRIES: c_int = 3;
pub(crate) const SIFT_SRC_PAD: usize = 64;
pub(crate) const SIFT_SRC_CAL: c_int = 128;
pub(crate) const SIFT_SRC_MAX_RDIMS: usize = 6;

/// C-ABI `SiftTblRec` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblRec {
    pub len: u32,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub inline_len: u16,
    pub aux: u32,
    pub token: u32,
}

/// C-ABI `SiftTblSeg` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftTblSeg {
    pub gen_id: u64,
    pub hdr: u32,
    pub _pad0: u32,
    pub vbase: u64,
    pub vcap: u32,
    pub npages: u32,
    pub page: [u32; SIFT_TBL_MAX_WBUF_PAGES],
}

impl Default for CSiftTblSeg {
    fn default() -> Self {
        Self {
            gen_id: 0,
            hdr: 0,
            _pad0: 0,
            vbase: 0,
            vcap: 0,
            npages: 0,
            page: [0; SIFT_TBL_MAX_WBUF_PAGES],
        }
    }
}

/// C-ABI `SiftTblScanSeg` (`src/table/f1/scan_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblScanSeg {
    pub gen_id: u64,
    pub vbase: u64,
    pub hdr: u32,
    pub vcap: u16,
    pub npages: u16,
}

/// C-ABI `SiftTblKeyState` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblKeyState {
    pub known: bool,
    pub _pad: [u8; 7],
    pub rows: i64,
    pub units: i64,
    pub units_per_key: f64,
    pub out_of_order_pct: f64,
}

/// C-ABI `SiftTblMaintain` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblMaintain {
    pub busy: bool,
    pub _pad0: [u8; 7],
    pub dead_rows: i64,
    pub promoted: c_int,
    pub merged: c_int,
    pub blocks_before: u32,
    pub blocks_after: u32,
}

/// C-ABI `SiftTblScanState` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblScanState {
    pub st: *mut c_void,
    pub wbuf: *mut CSiftTblSeg,
    pub nwbuf: c_int,
    pub _pad: u32,
    pub vers: *mut c_void,
    pub snapshot: *mut c_void,
}

/// C-ABI `SiftTblAbortScan` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblAbortScan {
    pub seg: c_int,
    pub unit: u32,
}

/// C-ABI `SiftTblKeyRuns` (`src/table/f1/table.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblKeyRuns {
    pub mcxt: *mut c_void,
    pub n: c_int,
    pub cap: c_int,
    pub run: *mut [u64; 2],
}

/// C-ABI `SiftTblLayout` (`src/table/f1/seg_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblLayout {
    pub schema: *mut c_void,
    pub natts: c_int,
    pub _pad0: u32,
    pub leaf: *mut c_int,
    pub exc: c_int,
    pub _pad1: u32,
    pub shred: *mut c_void,
    pub first: *mut c_int,
}

/// C-ABI `SealWriter` (`src/table/f1/seg_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSealWriter {
    pub rel: *mut c_void,
    pub l: *const CSiftTblLayout,
    pub policy: *const c_void,
    pub cxt: *mut c_void,
    pub batch: *mut c_void,
    pub wt: *mut c_void,
    pub w: *mut c_void,
    pub expect: u64,
    pub format: c_int,
    pub _pad: u32,
    pub budget: usize,
}

impl Default for CSealWriter {
    fn default() -> Self {
        Self {
            rel: core::ptr::null_mut(),
            l: core::ptr::null(),
            policy: core::ptr::null(),
            cxt: core::ptr::null_mut(),
            batch: core::ptr::null_mut(),
            wt: core::ptr::null_mut(),
            w: core::ptr::null_mut(),
            expect: 0,
            format: 0,
            _pad: 0,
            budget: 0,
        }
    }
}

#[inline]
pub(crate) fn tid_key(tid: CItemPointerData) -> u64 {
    (u64::from(tid.block()) << 16) | u64::from(tid.ip_posid)
}

#[inline]
pub(crate) fn key_tid(key: u64) -> CItemPointerData {
    CItemPointerData::new((key >> 16) as u32, (key & 0xFFFF) as u16)
}

/* ---- Format 1 leaf op codes (`200..399`, handled in src/host_pg/table_f1_pg_ext.c) ---- */

pub(crate) const OP_F1_SLOT_OPS: u32 = 200;
pub(crate) const OP_F1_AM_MISC: u32 = 201;
pub(crate) const OP_F1_TEST_SQL: u32 = 202;
pub(crate) const OP_F1_WBUF_IO: u32 = 210;
pub(crate) const OP_F1_DIR_IO: u32 = 211;
pub(crate) const OP_F1_TOMB_IO: u32 = 212;
pub(crate) const OP_F1_LANE_IO: u32 = 213;
pub(crate) const OP_F1_CORE_MISC: u32 = 214;
pub(crate) const OP_F1_DML_IO: u32 = 215;
pub(crate) const OP_F1_CSEG_IO: u32 = 220;
pub(crate) const OP_F1_COLW_IO: u32 = 221;
pub(crate) const OP_F1_VERIFY_KO: u32 = 222;
pub(crate) const OP_F1_SQL_INSPECT: u32 = 223;
pub(crate) const OP_F1_GSCAN_IO: u32 = 230;
pub(crate) const OP_F1_COL_SRC: u32 = 231;
pub(crate) const OP_F1_READER_IO: u32 = 240;
pub(crate) const OP_F1_SRCSEL_IO: u32 = 241;
pub(crate) const OP_F1_SCAN_IO: u32 = 250;
pub(crate) const OP_F1_SCAN_EXEC: u32 = 251;
pub(crate) const OP_F1_INDEX_BUILD: u32 = 252;
pub(crate) const OP_F1_LAYOUT_IO: u32 = 260;
pub(crate) const OP_F1_DATUM_IO: u32 = 261;
pub(crate) const OP_F1_REFUSAL_IO: u32 = 262;
pub(crate) const OP_F1_LOAD_IO: u32 = 263;
pub(crate) const OP_F1_PAR_RING: u32 = 264;
pub(crate) const OP_F1_VAC_IO: u32 = 270;
pub(crate) const OP_F1_MAINT_WK: u32 = 271;
pub(crate) const OP_F1_CLUSTER_IO: u32 = 272;
pub(crate) const OP_F1_VALIDATE_IO: u32 = 273;

/* ---- Format 1 non-throwing query codes (`200..299`) ---- */

pub(crate) const Q_F1_XID_OP: u32 = 200;
pub(crate) const Q_F1_SNAP_OP: u32 = 201;
pub(crate) const Q_F1_REL_FIELDS: u32 = 202;
pub(crate) const Q_F1_DIR_FIELDS: u32 = 203;
pub(crate) const Q_F1_GUC_VAL: u32 = 204;
pub(crate) const Q_F1_PAGE_FIELDS: u32 = 205;
pub(crate) const Q_F1_SLOT_FIELDS: u32 = 206;
pub(crate) const Q_F1_MCXT_OP: u32 = 207;
pub(crate) const Q_F1_CSEG_FIELDS: u32 = 208;
pub(crate) const Q_F1_SCAN_FIELDS: u32 = 209;
pub(crate) const Q_F1_TUP_FIELDS: u32 = 210;
pub(crate) const Q_F1_GSCAN_FIELDS: u32 = 211;
pub(crate) const Q_F1_READER_FIELDS: u32 = 212;
pub(crate) const Q_F1_LOAD_FIELDS: u32 = 213;
pub(crate) const Q_F1_VAC_FIELDS: u32 = 214;
pub(crate) const Q_F1_SERIAL_CONFLICT: u32 = 215;
pub(crate) const Q_F1_INVARIANT_FAIL: u32 = 216;

#[inline]
pub(crate) fn t1_xid_dirty_status(xid: u32) -> i32 {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 0,
    ) as i32
}
#[inline]
pub(crate) fn t1_xid_mvcc_status(xid: u32, snap: *mut c_void, locked_ok: bool) -> i32 {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        snap,
        (usize::from(locked_ok)) as *const c_void,
        (i64::from(xid) << 4) | 1,
    ) as i32
}
#[inline]
pub(crate) fn t1_xid_mvcc_visible(status: i32, cmin: u32, snap: *mut c_void) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        snap,
        (status as usize) as *const c_void,
        (i64::from(cmin) << 4) | 2,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_self_visible(xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 3,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_in_progress(xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 4,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_did_abort(xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 5,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_is_current(xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 6,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_removable(rel: *mut c_void, xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        rel,
        core::ptr::null(),
        (i64::from(xid) << 4) | 7,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_did_commit(xid: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        core::ptr::null(),
        core::ptr::null(),
        (i64::from(xid) << 4) | 8,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_precedes(a: u32, b: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        (a as usize) as *const c_void,
        core::ptr::null(),
        (i64::from(b) << 4) | 9,
    ) != 0
}
#[inline]
pub(crate) fn t1_xid_follows(a: u32, b: u32) -> bool {
    crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_XID_OP,
        (a as usize) as *const c_void,
        core::ptr::null(),
        (i64::from(b) << 4) | 10,
    ) != 0
}
#[inline]
pub(crate) unsafe fn t1_snap_info(snap: *mut c_void, stype_out: *mut i32, curcid_out: *mut u32) {
    let packed = crate::r3_tbl2_ffi::tbl_leaf::tbl_q(Q_F1_SNAP_OP, snap, core::ptr::null(), 0);
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *stype_out = (packed & 0xFFFF_FFFF) as i32;
        *curcid_out = (packed >> 32) as u32;
    }
}
#[inline]
pub(crate) fn t1_snap_set_dirty(snap: *mut c_void, xmin: u32, xmax: u32, spec_token: u32) {
    let _ = crate::r3_tbl2_ffi::tbl_leaf::tbl_q(
        Q_F1_SNAP_OP,
        snap,
        (u64::from(xmin) | (u64::from(xmax) << 32)) as usize as *const c_void,
        (i64::from(spec_token) << 4) | 1,
    );
}
#[inline]
pub(crate) fn t1_serial_conflict_out(rel: *mut c_void, xid: u32, snap: *mut c_void) {
    let _ = crate::r3_tbl2_ffi::tbl_leaf::tbl_q(Q_F1_SERIAL_CONFLICT, rel, snap, i64::from(xid));
}
#[inline]
pub(crate) unsafe fn t1_rel_id_tomb_gen(
    st: *const c_void,
    relid_out: *mut u32,
    relnum_out: *mut u32,
    tomb_gen_out: *mut u64,
) {
    let ids = crate::r3_tbl2_ffi::tbl_leaf::tbl_q(Q_F1_REL_FIELDS, st, core::ptr::null(), 13);
    let tg = crate::r3_tbl2_ffi::tbl_leaf::tbl_q(Q_F1_REL_FIELDS, st, core::ptr::null(), 14);
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *relid_out = (ids & 0xFFFF_FFFF) as u32;
        *relnum_out = (ids >> 32) as u32;
        *tomb_gen_out = tg;
    }
}
#[inline]
pub(crate) fn t1_invariant_fail(msg: *const c_char) -> ! {
    let _ =
        crate::r3_tbl2_ffi::tbl_leaf::tbl_q(Q_F1_INVARIANT_FAIL, msg.cast(), core::ptr::null(), 0);
    unreachable!()
}
#[inline]
pub(crate) fn t1_xact_wait_try(
    rel: *mut c_void,
    xid: u32,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    let mut a = crate::r3_tbl2_ffi::tbl_leaf::SiftTblLeafArgs::default();
    a.p[0] = rel;
    a.u[0] = u64::from(xid);
    a.i[0] = 5;
    a.i[1] = 0;
    // SAFETY: `sift_tbl_leaf_op` wraps `XactLockTableWait` in `SIFT_HOST_TRY`.
    unsafe {
        crate::r3_tbl2_ffi::tbl_leaf::sift_tbl_leaf_op(
            crate::f1_tbl_dml_ffi::f1_c_prims::OP_F1_PG_XACT,
            &mut a,
            err,
        )
    }
}

#[allow(dead_code)]
fn _keep_c_char(_: *const c_char) {}
