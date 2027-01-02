//! Test-only column/F1 PG leaf implementations and parallel test worker ported from `postgres/test/col.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::agg::{SAGG_COUNT_STAR, SAGG_SUM};
use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL, SIFT_COLT_UUID};
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{HostMemCtx, HostRel, SIFT_BUF_LOCK_EXCLUSIVE, SIFT_BUF_LOCK_SHARE, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::agg_types::{CSiftAggCall, CSiftAggCol, CSiftAggSpec};
use sift_pg_base::abi::consts::ACCESS_SHARE_LOCK;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::guard::{copy_opt, opt_slice, run_ffi};
use sift_pg_base::pg::{PgError, guard, pg_entry, pg_try_call};
use sift_pg_base::sys::pg as pg_sys;
use sift_pg_base::zero::FromZeros;

pub(super) type Handle = *mut c_void;
pub(super) type ErrorBuf = *mut SiftErrBuf;
pub(super) type Status = SiftStatus;

pub(super) const KEY_SHARED: u64 = 0x5352_5041_52;
pub(super) const PAR_KEYS: usize = 64;
pub(super) const PAR_RUN: u32 = 1;
pub(super) const WAIT_KEY: u32 = 0x51F7;
const SIFT_LANES: usize = 8;
const SIFT_SEG_WBUF_OPEN: u8 = 3;
pub(super) const SIFT_FORMAT_MAJOR: u16 = 1;
pub(super) const SIFT_COL_ROUND_NEAREST: c_int = 0;
pub(super) const UUID_LEN: u32 = 16;
pub(super) const BT_GREATER_STRATEGY: u16 = 5;
pub(super) const F_INT8GT: u32 = 413;
pub(super) const INDEX_VAR: i32 = 65002;
pub(super) const RELKIND_INDEX: c_char = b'i' as c_char;

#[cfg(feature = "sb-shift-3")]
pub(super) const SIFT_SB_SHIFT: u64 = 3;
#[cfg(not(feature = "sb-shift-3"))]
pub(super) const SIFT_SB_SHIFT: u64 = 10;

unsafe extern "C-unwind" {
    pub(super) fn sift_test_wait(key: c_int);
}
unsafe extern "C" {
    pub(super) static mut sift_test_eq_sel_cnt: i64;
    pub(super) static mut sift_test_seg_flip_at: u64;
    pub(super) static mut sift_test_seg_flip_mask: u8;
    pub(super) static mut sift_cwbuf_fail_grow: c_int;
    pub(super) fn sift_run_in_subxact(
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        run_cx: *mut HostMemCtx,
        err_cx: *mut HostMemCtx,
        flags: c_int,
    ) -> *mut pg_sys::ErrorData;
    pub(super) fn sift_cunit_keyed_load(v: *mut c_void);
    pub(super) fn sift_cunit_page_block(v: *mut c_void, uref: u32, col: u32) -> u32;
    pub(super) fn sift_cunit_page_offmask(v: *mut c_void, col: u32, out: *mut c_void);
    pub(super) fn sift_scope_journals_probe(idx: *mut c_void, a: c_int, b: c_int, failed: *mut bool) -> i64;
    pub(super) fn sift_scope_njournals(sp: *const c_void) -> i64;
    pub(super) fn sift_lane_read_locked(idx: *mut c_void, blk: u32, lock: c_int) -> pg_sys::Buffer;
    pub(super) fn sift_lane_blocks(idx: *mut c_void, e: *const c_void, nb: *mut c_int) -> *mut u32;
    pub(super) fn sift_dir_free(snap: *mut c_void);
    pub(super) fn sift_dirchain_parts(chain: *const c_void, out: *mut *mut c_void) -> i64;
    pub(super) fn sift_maint_lock(idx: *mut c_void, exclusive: bool);
    pub(super) fn sift_maint_unlock(idx: *mut c_void);
    pub(super) fn sift_errctx_push_diagnostic(ctx: *mut c_void, relid: u32);
    pub(super) fn sift_f1_idx_layout(rel: *mut c_void) -> *const CStoreLayout;
    pub(super) fn sift_f1_idx_stats(rel: *mut c_void, out: *mut c_void);
    pub(super) fn sift_col_dv_record_keys(st: *mut c_void, raw: *mut c_void, slots: u32, keys: *mut *mut c_void)
    -> u64;
    pub(super) fn sift_col_dv_settle_end(st: *mut c_void);
    pub(super) fn sift_col_interval_lanes(iv: *const c_void, hi: *mut i64, lo: *mut i64, md: *mut i64);
    pub(super) fn sift_col_lanes_interval(hi: i64, lo: i64, md: i64) -> *mut c_void;
    pub(super) fn sift_col_numeric_image(d: pg_sys::Datum, len: *mut u32, dscale: *mut i32) -> *const u8;
    pub(super) fn sift_col_numeric_wide_key(
        scale: i32,
        d: pg_sys::Datum,
        round: c_int,
        hi: *mut i64,
        lo: *mut i64,
    ) -> c_int;
    pub(super) fn sift_col_image_numeric(p: *const c_void, len: u32, dscale: i32) -> pg_sys::Datum;
    pub(super) fn sift_col_w128_numeric(val: i128, scale: i32) -> pg_sys::Datum;
}

#[repr(C)]
pub(super) struct CStoreLayout {
    pub(super) nleaves: c_int,
}

#[inline]
pub(super) unsafe fn leaf_try(eb: ErrorBuf, f: impl FnOnce() -> Result<(), SiftError>) -> Status {
    // SAFETY: catches PG longjmp and writes error into `eb`.
    unsafe { run_ffi(eb, || pg_try_call(f)?) }
}

#[repr(C)]
pub(super) struct CSiftZoneOps {
    pub(super) table_text: bool,
    pub(super) table_star: bool,
    pub(super) table_json: bool,
    pub(super) batch_cols: c_int,
    pub(super) in_keys_max: u32,
    pub(super) compile_quals:
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut HostMemCtx) -> *mut c_void,
    pub(super) bind_quals: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    pub(super) quals_keys: unsafe extern "C" fn(*const c_void, *mut *mut c_void, *mut c_int) -> bool,
    pub(super) scan_table: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
        *const u64,
        c_int,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ),
    pub(super) scan_run: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        c_int,
        *mut c_void,
        *const u64,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
    ),
}

#[repr(C)]
pub(super) struct CSiftDictOps {
    pub(super) has_dict32: unsafe extern "C" fn(u32, bool, c_int) -> bool,
}

#[repr(C)]
pub(super) struct CSiftStoreOpsHead {
    pub(super) name: *const c_char,
    pub(super) any_am: bool,
    pub(super) owns_rel: *const c_void,
    pub(super) schema: Option<unsafe extern "C" fn(u32, bool, *mut c_void) -> bool>,
}

#[repr(C)]
pub(super) struct CSiftStoreParOps {
    pub(super) begin: unsafe extern "C" fn(
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        c_int,
        *const c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *mut c_void,
        Option<
            unsafe extern "C" fn(
                *mut c_void,
                *const sift_pg_col::host::types::agg::CSiftBatchSel,
                *const *mut sift_pg_col::host::types::agg::CSiftVec,
                *const *mut sift_pg_col::host::types::agg::CSiftVec,
            ),
        >,
        *mut c_void,
    ) -> *mut c_void,
    pub(super) plan: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void),
    pub(super) morsel_begin: unsafe extern "C" fn(*mut c_void, *const u64, u32),
    pub(super) morsel: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, u32, u32),
    pub(super) unmatched: unsafe extern "C" fn(*mut c_void),
    pub(super) end: unsafe extern "C" fn(*mut c_void),
}

#[repr(C)]
pub(super) struct CSiftColF1RelHead {
    pub(super) nconn: c_int,
    pub(super) conn_found: [c_int; 8],
    pub(super) policy: *mut c_void,
    pub(super) pagg: [u8; 0],
}

#[repr(C)]
pub(super) struct CSiftTombHdr {
    pub(super) magic: u32,
    pub(super) pad: u32,
    pub(super) nentries: u64,
    pub(super) chan: sift_pg_f1::tomb::write::CSiftTombChan,
    pub(super) keys: [u8; 16],
}

#[inline]
const fn col_def_value_lanes(def: &sift_pg_base::abi::sift_types::SiftColDef) -> c_int {
    if def.kind == SIFT_COLT_INTERVAL {
        3
    } else if def.kind == 3 && def.store != SIFT_COLS_STR && (def.flags & 0x04) != 0 {
        2
    } else {
        1
    }
}

/* ---- Query test callbacks (`sift_qt_cbs`) ---- */

unsafe extern "C" fn qt_parse_special(
    def_p: *const c_void,
    tok: *const c_char,
    v_p: *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: test-only value parser matching `col.c:qt_parse_special`.
    unsafe {
        leaf_try(eb, || {
            let def = &*def_p.cast::<sift_pg_base::abi::sift_types::SiftColDef>();
            let v = &mut *v_p.cast::<sift_pg_col::host::types::SiftColValueC>();
            let lanes = col_def_value_lanes(def);
            if lanes > 1 && def.kind == SIFT_COLT_INTERVAL {
                let d = pg_sys::DirectFunctionCall3Coll(Some(pg_sys::interval_in), 0, tok.addr(), 0, (-1i32) as usize);
                let (mut hi, mut md) = (0i64, 0i64);
                sift_col_interval_lanes(ptr::with_exposed_provenance(d), &mut hi, &mut v.lo, &mut md);
                v.v = hi as usize;
            } else if lanes > 1 {
                let d = pg_sys::DirectFunctionCall3Coll(Some(pg_sys::numeric_in), 0, tok.addr(), 0, (-1i32) as usize);
                let mut dscale = 0i32;
                if def.store == SIFT_COLS_STR {
                    v.v = sift_col_numeric_image(d, &mut v.len, &mut dscale).addr();
                } else {
                    let mut hi = 0i64;
                    if sift_col_numeric_wide_key(i32::from(def.scale), d, SIFT_COL_ROUND_NEAREST, &mut hi, &mut v.lo)
                        == 2
                    {
                        let ts = core::str::from_utf8(cstr_bytes(tok)).unwrap_or("");
                        return Err(SiftError::invalid(format!(
                            "sift test: \"{ts}\" is not a number of a wide numeric leaf"
                        )));
                    }
                    v.v = hi as usize;
                }
            } else if def.kind == SIFT_COLT_UUID {
                let d = pg_sys::DirectFunctionCall1Coll(Some(pg_sys::uuid_in), 0, tok.addr());
                v.v = d;
                v.len = UUID_LEN;
            }
            Ok(())
        })
    }
}

unsafe extern "C" fn qt_value_lanes(def_p: *const c_void) -> c_int {
    // SAFETY: caller provides a valid `SiftColDef`.
    unsafe { col_def_value_lanes(&*def_p.cast::<sift_pg_base::abi::sift_types::SiftColDef>()) }
}

unsafe extern "C" fn qt_check_holdoff(after: bool, eb: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: checks `InterruptHoldoffCount` is zero.
    unsafe {
        leaf_try(eb, || {
            if pg_sys::InterruptHoldoffCount != 0 {
                return Err(SiftError::invariant(if after {
                    "the column source holds a buffer lock after reading a unit"
                } else {
                    "the column source holds a buffer lock between calls"
                }));
            }
            Ok(())
        })
    }
}

unsafe extern "C" fn qt_dict_hash(d_p: *const c_void, code: u32) -> u64 {
    // SAFETY: reads string entry `code` from `SiftColDictC` and hashes with `hash_bytes_seeded`.
    unsafe {
        let d = &*d_p.cast::<sift_pg_col::host::types::SiftColDictC>();
        let off = *d.off.add(code as usize) as usize;
        let len = (*d.off.add(code as usize + 1) as usize) - off;
        sift_pg_base::hash::hash_bytes_seeded(opt_slice(d.bytes.add(off).cast::<u8>(), len), 0)
    }
}

#[repr(C)]
pub(super) struct QtCbs {
    parse_special: unsafe extern "C" fn(*const c_void, *const c_char, *mut c_void, *mut SiftErrBuf) -> SiftStatus,
    value_lanes: unsafe extern "C" fn(*const c_void) -> c_int,
    check_holdoff: unsafe extern "C" fn(bool, *mut SiftErrBuf) -> SiftStatus,
    dict_str_hash: unsafe extern "C" fn(*const c_void, u32) -> u64,
}
// SAFETY: contains only immutable function pointers.
unsafe impl Sync for QtCbs {}
pub(super) static SIFT_QT_CBS: QtCbs = QtCbs {
    parse_special: qt_parse_special,
    value_lanes: qt_value_lanes,
    check_holdoff: qt_check_holdoff,
    dict_str_hash: qt_dict_hash,
};

/* ---- Directory / JSONB / Visibility callbacks ---- */

#[repr(C)]
pub(super) struct PartDamage {
    pub(super) generation: u64,
    pub(super) entry: sift_pg_col::host::types::agg::SiftSegEntry,
    pub(super) lo: [u8; SIFT_BOUND_BYTES],
}

#[repr(C)]
pub(super) struct PartShift {
    pub(super) first: u32,
    pub(super) n: u32,
    pub(super) lo: [u8; SIFT_BOUND_BYTES],
}

#[repr(C)]
pub(super) struct ScopeVisCtx {
    pub(super) vis: *mut c_void,
    pub(super) slot: *mut pg_sys::TupleTableSlot,
}

pub(super) unsafe extern "C" fn dyn_jsonb_eq_cb(orig: *const u8, got: *const u8, got_len: usize) -> bool {
    // SAFETY: copies `got` into an aligned PG allocation and compares two `JsonbContainer`s.
    unsafe {
        let gj = pg_sys::palloc(got_len);
        copy_opt(got, gj.cast::<u8>(), got_len);
        let eq = pg_sys::compareJsonbContainers(orig.cast_mut().cast(), gj.cast()) == 0;
        pg_sys::pfree(gj);
        eq
    }
}

pub(super) unsafe extern "C" fn damage_switch(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to `PartDamage` on caller's stack.
    unsafe {
        let pd = &*arg.cast::<PartDamage>();
        sift_pg_f1::core::dirpart::sift_dir_part_replace(
            &pd.generation,
            1,
            (&raw const pd.entry).cast(),
            1,
            (&raw const pd.lo).cast(),
        );
    }
}

pub(super) unsafe extern "C" fn shift_partition(
    _m: *mut sift_abi::handles::SiftMetaPageData,
    d_p: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: `arg` points to `PartShift` and `d_p` is `CSiftF1DirHeader` followed by `CSiftSegEntry[]`.
    unsafe {
        let ps = &*arg.cast::<PartShift>();
        let segs = d_p
            .cast::<sift_pg_f1::store::types::CSiftF1DirHeader>()
            .add(1)
            .cast::<sift_pg_f1::store::types::CSiftSegEntry>();
        let n = ps.n as usize;
        let mut gens = Vec::with_capacity(n);
        for i in 0..n {
            gens.push((*segs.add(ps.first as usize + i)).generation);
        }
        sift_pg_f1::core::dirpart::sift_dir_part_replace(
            gens.as_ptr(),
            ps.n as c_int,
            segs.add(ps.first as usize).cast(),
            ps.n as c_int,
            (&raw const ps.lo).cast(),
        );
    }
}

pub(super) unsafe extern "C" fn clear_floor(
    meta_p: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    _arg: *mut c_void,
) {
    // SAFETY: zeroes `scope_floor` array in `CSiftF1MetaPage`.
    unsafe {
        let m = &mut *meta_p.cast::<sift_pg_f1::store::types::CSiftF1MetaPage>();
        m.scope_floor.fill(Default::default());
    }
}

pub(super) unsafe extern "C" fn set_hash(
    meta_p: *mut sift_abi::handles::SiftMetaPageData,
    _d: *mut sift_abi::handles::SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    // SAFETY: writes new `analyzer_hash` into `CSiftF1MetaPage`.
    unsafe {
        let m = &mut *meta_p.cast::<sift_pg_f1::store::types::CSiftF1MetaPage>();
        m.analyzer_hash = *arg.cast::<u32>();
    }
}

pub(super) unsafe extern "C" fn scope_vis_fetch_cb(
    cp: *mut c_void,
    tid: *mut sift_abi::ffi::CItemPointerData,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: fetches `tid` via `sift_vis_fetch` into the caller's slot.
    unsafe {
        leaf_try(eb, || {
            let ctx = &*cp.cast::<ScopeVisCtx>();
            *ok = sift_pg_runtime::csys::vis_entry::sift_vis_fetch(ctx.vis.cast(), tid.cast(), ctx.slot.cast());
            Ok(())
        })
    }
}

/* ---- Parallel store test worker ---- */

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct ParQuery {
    pub(super) relid: u32,
    pub(super) is_table: bool,
    pub(super) key_att: c_int,
    pub(super) sum_att: c_int,
    pub(super) qual_att: c_int,
    pub(super) qual_gt: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct Participant {
    pub(super) n: [i64; PAR_KEYS],
    pub(super) sum: [i64; PAR_KEYS],
    pub(super) batches: i64,
    pub(super) runs: i64,
}

#[repr(C)]
pub(super) struct ParShared {
    pub(super) q: ParQuery,
    pub(super) next_run: AtomicU32,
    pub(super) ngranules: u32,
    pub(super) nstaged: u32,
    pub(super) nparticipants: c_int,
    pub(super) staged_off: usize,
    pub(super) part: [Participant; 0],
}

#[inline]
pub(super) const fn buffer_align(sz: usize) -> usize {
    (sz + 31) & !31
}

pub(super) unsafe fn par_make_spec(q: &ParQuery) -> Result<*mut CSiftAggSpec, SiftError> {
    // SAFETY: allocates and populates `CSiftAggSpec` in the current PostgreSQL context.
    unsafe {
        let ops = &*sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(q.relid, q.is_table)
            .cast::<CSiftStoreOpsHead>();
        let mut sc_slot = core::mem::MaybeUninit::<sift_pg_f1::abi::ws::SiftStoreSchemaC>::zeroed();
        let sc = &mut *sc_slot.as_mut_ptr();
        if let Some(schema_fn) = ops.schema {
            let _ = schema_fn(q.relid, q.is_table, (&raw mut *sc).cast());
        }
        let cx = sift_pg_base::pg::mcxt_current();
        let spec = sift_pg_base::pg::server::MemoryContextAllocZero(cx, core::mem::size_of::<CSiftAggSpec>())
            .cast::<CSiftAggSpec>();
        let key = sift_pg_base::pg::server::MemoryContextAllocZero(cx, core::mem::size_of::<CSiftAggCol>())
            .cast::<CSiftAggCol>();
        let naggs: usize = if q.sum_att > 0 { 2 } else { 1 };
        let agg = sift_pg_base::pg::server::MemoryContextAllocZero(cx, naggs * core::mem::size_of::<CSiftAggCall>())
            .cast::<CSiftAggCall>();
        (*spec).relid = q.relid;
        (*spec).is_table = q.is_table;
        (*spec).keys = CountedArray::from_raw(key, 1)?;
        (*spec).calls = CountedArray::from_raw(agg, naggs)?;
        (*key).attno = q.key_att;
        (*key).typid = (*sc.atts.add((q.key_att - 1) as usize)).typid;
        (*agg).kind = SAGG_COUNT_STAR;
        (*agg).restype = sift_abi::pg::INT8OID;
        if q.sum_att > 0 {
            let a1 = &mut *agg.add(1);
            a1.kind = SAGG_SUM;
            a1.arg.attno = q.sum_att;
            a1.arg.typid = (*sc.atts.add((q.sum_att - 1) as usize)).typid;
            a1.restype = sift_abi::pg::INT8OID;
        }
        Ok(spec)
    }
}

pub(super) unsafe fn par_index_keys(q: &ParQuery, key: *mut pg_sys::ScanKeyData) -> c_int {
    if q.qual_att == 0 {
        return 0;
    }
    // SAFETY: initializes `ScanKeyData` for `qual_att > qual_gt`.
    unsafe {
        let ops =
            &*sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(q.relid, false).cast::<CSiftStoreOpsHead>();
        let mut sc_slot = core::mem::MaybeUninit::<sift_pg_f1::abi::ws::SiftStoreSchemaC>::zeroed();
        let sc = &mut *sc_slot.as_mut_ptr();
        if let Some(schema_fn) = ops.schema {
            let _ = schema_fn(q.relid, false, (&raw mut *sc).cast());
        }
        let t = (*sc.atts.add((q.qual_att - 1) as usize)).typid;
        let dv = match t {
            sift_abi::pg::INT2OID => (q.qual_gt as i16) as usize,
            sift_abi::pg::INT4OID => (q.qual_gt as i32) as usize,
            _ => q.qual_gt as usize,
        };
        pg_sys::ScanKeyInit(key, q.qual_att as i16, BT_GREATER_STRATEGY, F_INT8GT, dv);
        1
    }
}

pub(super) unsafe fn par_participate(s: *mut ParShared, slot: usize) {
    // SAFETY: participates in the shared parallel store scan as leader (0) or worker (1..).
    unsafe {
        let s_ref = &*s;
        let p = (&raw mut (*s).part).cast::<Participant>().add(slot);
        let ops = &*sift_pg_runtime::crt::host::store::sift_store_ops_for_oid(s_ref.q.relid, false);
        let par = &*ops.par.cast::<CSiftStoreParOps>();
        let idx = pg_sys::index_open(s_ref.q.relid, ACCESS_SHARE_LOCK);
        let heap = pg_sys::table_open((*(*idx).rd_index).indrelid, ACCESS_SHARE_LOCK);
        let mut stats = <sift_pg_agg_exec::abi::spec::CSiftAggScanStats as FromZeros>::new_zeroed();
        let mut key = core::mem::MaybeUninit::<pg_sys::ScanKeyData>::zeroed();
        let nkeys = par_index_keys(&s_ref.q, key.as_mut_ptr());
        let Ok(spec) = par_make_spec(&s_ref.q) else { return };
        let scan = (par.begin)(
            spec.cast(),
            heap.cast(),
            idx.cast(),
            key.as_mut_ptr().cast(),
            nkeys,
            ptr::null(),
            pg_sys::GetActiveSnapshot().cast(),
            (&raw mut stats).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            Some(sift_pg_col::test::scope::sift_test_par_count_rows),
            p.cast(),
        );
        let staged = s.cast::<u8>().add(s_ref.staged_off).cast::<u64>();
        let rref = staged.add(s_ref.nstaged as usize).cast::<c_void>();
        (par.morsel_begin)(scan, staged, s_ref.nstaged);
        loop {
            let run = s_ref.next_run.fetch_add(1, Ordering::Relaxed);
            if run.saturating_mul(PAR_RUN) >= s_ref.ngranules {
                break;
            }
            let start = run * PAR_RUN;
            let count = PAR_RUN.min(s_ref.ngranules - start);
            let _ = (par.morsel)(scan, ptr::null_mut(), rref, start, count);
            (*p).runs += 1;
        }
        (par.end)(scan);
        pg_sys::table_close(heap, ACCESS_SHARE_LOCK);
        pg_sys::index_close(idx, ACCESS_SHARE_LOCK);
    }
}

#[pg_entry(export, abi = "C", entry = sift_store_par_test_worker)]
pub unsafe fn store_par_test_worker(_seg: *mut pg_sys::dsm_segment, toc: *mut pg_sys::shm_toc) -> Result<(), PgError> {
    // SAFETY: runs the parallel worker slice on the shared `ParShared` TOC allocation.
    guard(|| unsafe {
        let s = pg_sys::shm_toc_lookup(toc, KEY_SHARED, false).cast::<ParShared>();
        par_participate(s, (pg_sys::ParallelWorkerNumber + 1) as usize);
    })?;
    Ok(())
}

/* ---- Wbuf test callbacks (`wt_cbs`) ---- */

#[repr(C)]
struct CWbufHint {
    generation: u64,
    tail: [u32; SIFT_LANES],
}

#[repr(C)]
struct CLaneHead {
    nrecs: u16,
    flags: u16,
    next: u32,
}

#[repr(C)]
struct CColPageHead {
    lane: CLaneHead,
    kmin: i64,
    kmax: i64,
}

unsafe extern "C" fn wt_lock_busy(idx_p: *mut c_void, hint: *mut CWbufHint, rnd: u64, bufs: *mut c_int) -> c_int {
    // SAFETY: test-only wbuf contention helper matching `col.c:wt_lock_busy`.
    unsafe {
        let snap = sift_pg_f1::store::abi::sift_dir_read(idx_p.cast());
        let mut n = 0usize;
        let segs_ptr = snap.add(1).cast::<sift_pg_f1::store::types::CSiftSegEntry>();
        let segs = opt_slice(segs_ptr, (*snap).nsegs.max(0) as usize);
        for seg in segs {
            if seg.kind != SIFT_SEG_WBUF_OPEN {
                continue;
            }
            let mut hdr = <sift_pg_f1::lane::lane::CSiftWbufHeaderData as FromZeros>::new_zeroed();
            sift_pg_f1::lane::write::sift_lane_read_header(&*idx_p.cast::<HostRel>(), seg, &mut hdr);
            (*hint).generation = if (*hint).generation == seg.generation { (*hint).generation } else { 0 };
            for l in 0..SIFT_LANES {
                (*hint).tail[l] = hdr.lanes[l].tail;
            }
            if (*hint).generation != 0 {
                let lim = (rnd % 7) as usize;
                for k in 0..lim {
                    let lane_idx = (pg_sys::MyProcNumber as usize + k) % SIFT_LANES;
                    *bufs.add(n) =
                        sift_lane_read_locked(idx_p, hdr.lanes[lane_idx].tail, c_int::from(SIFT_BUF_LOCK_EXCLUSIVE));
                    n += 1;
                }
            }
        }
        sift_dir_free(snap.cast());
        n as c_int
    }
}

unsafe extern "C" fn wt_unlock_busy(bufs: *const c_int, n: c_int) {
    // SAFETY: releases buffers previously locked by `wt_lock_busy`.
    unsafe {
        for &b in opt_slice(bufs, n.max(0) as usize) {
            pg_sys::UnlockReleaseBuffer(b);
        }
    }
}

unsafe extern "C" fn wt_fail_grow(n: c_int) {
    // SAFETY: sets single-backend test fault counter.
    unsafe { sift_cwbuf_fail_grow = n };
}

unsafe extern "C" fn wt_lane_blocks(idx: *mut c_void, e: *const c_void, nb: *mut c_int) -> *mut u32 {
    // SAFETY: delegates to C `sift_lane_blocks`.
    unsafe { sift_lane_blocks(idx, e, nb) }
}

unsafe extern "C" fn wt_page_head(
    idx: *mut c_void,
    blk: u32,
    nrecs: *mut u16,
    flags: *mut u16,
    kmin: *mut i64,
    kmax: *mut i64,
) {
    // SAFETY: locks and reads `CColPageHead` from lane page `blk`.
    unsafe {
        let buf = sift_lane_read_locked(idx, blk, c_int::from(SIFT_BUF_LOCK_SHARE));
        let pg = pg_sys::BufferGetPage(buf).cast::<u8>();
        let h = &*pg.add(24).cast::<CColPageHead>();
        *nrecs = h.lane.nrecs;
        *flags = h.lane.flags;
        *kmin = h.kmin;
        *kmax = h.kmax;
        pg_sys::UnlockReleaseBuffer(buf);
    }
}

unsafe extern "C" fn wt_lanes_used(idx: *mut c_void, e: *const c_void) -> c_int {
    // SAFETY: walks lane pages to count non-empty lanes.
    unsafe {
        let mut hdr = <sift_pg_f1::lane::lane::CSiftWbufHeaderData as FromZeros>::new_zeroed();
        sift_pg_f1::lane::write::sift_lane_read_header(&*idx.cast::<HostRel>(), &*e.cast(), &mut hdr);
        let mut used = 0i32;
        for l in 0..SIFT_LANES {
            let mut any = false;
            let mut blk = hdr.lanes[l].head;
            while blk != u32::MAX {
                let buf = sift_lane_read_locked(idx, blk, c_int::from(SIFT_BUF_LOCK_SHARE));
                let pg = pg_sys::BufferGetPage(buf).cast::<u8>();
                let lh = &*pg.add(24).cast::<CLaneHead>();
                any |= lh.nrecs > 0;
                blk = lh.next;
                pg_sys::UnlockReleaseBuffer(buf);
            }
            if any {
                used += 1;
            }
        }
        used
    }
}

unsafe extern "C" fn wt_rand_u64() -> u64 {
    // SAFETY: calls PG's global PRNG.
    unsafe { pg_sys::pg_prng_uint64((&raw mut sift_pg_base::pg::externs::pg_global_prng_state).cast()) }
}

#[repr(C)]
pub(super) struct WtCbs {
    lock_busy: unsafe extern "C" fn(*mut c_void, *mut CWbufHint, u64, *mut c_int) -> c_int,
    unlock_busy: unsafe extern "C" fn(*const c_int, c_int),
    set_fail_grow: unsafe extern "C" fn(c_int),
    lane_blocks: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_int) -> *mut u32,
    page_head: unsafe extern "C" fn(*mut c_void, u32, *mut u16, *mut u16, *mut i64, *mut i64),
    lanes_used: unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int,
    global_rand_u64: unsafe extern "C" fn() -> u64,
}
// SAFETY: contains only immutable function pointers.
unsafe impl Sync for WtCbs {}
pub(super) static WT_CBS: WtCbs = WtCbs {
    lock_busy: wt_lock_busy,
    unlock_busy: wt_unlock_busy,
    set_fail_grow: wt_fail_grow,
    lane_blocks: wt_lane_blocks,
    page_head: wt_page_head,
    lanes_used: wt_lanes_used,
    global_rand_u64: wt_rand_u64,
};

/* ---- 44 `ColTestHost` leaf implementations ---- */

#[repr(C)]
pub(super) struct FlipCtx {
    pub(super) index: *mut c_void,
    pub(super) entry: *const c_void,
    pub(super) at: u64,
    pub(super) mask: u8,
    pub(super) cx: *mut HostMemCtx,
    pub(super) super_only: bool,
}

pub(super) unsafe extern "C" fn sift_test_flip_segment(arg: *mut c_void) {
    // SAFETY: test-only bit-flip verification callback run inside `sift_run_in_subxact`.
    unsafe {
        let ctx = &*arg.cast::<FlipCtx>();
        sift_test_seg_flip_at = ctx.at;
        sift_test_seg_flip_mask = ctx.mask;
        let seg = sift_pg_f1::leaf::segment_exports::sift_cseg_open(
            ctx.index.cast::<HostRel>().as_ref(),
            ctx.entry.cast::<sift_pg_bm25::SiftSegEntry>().as_ref(),
            ctx.cx.as_ref(),
        );
        if ctx.super_only {
            sift_pg_f1::leaf::segment_exports::sift_cseg_verify_super(seg.as_ref());
        } else {
            let _ = sift_pg_f1::leaf::segment_exports::sift_cseg_verify(seg.as_ref());
        }
        sift_test_seg_flip_at = u64::MAX;
        sift_pg_f1::leaf::segment_exports::sift_cseg_close(seg.as_ref());
    }
}
