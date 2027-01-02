//! PostgreSQL leaf helpers (`sift_pwt_*`) ported from `postgres/exec/agg/topn.c`.

use core::ffi::{c_char, c_int};
use core::mem::size_of;
use sift_abi::handles::PwtScopeUsage;
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap, PgCustomScanState};
use sift_host::SqlState;
use sift_pg_base::guard::{cstr_or_empty, opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::{pg_ereport, pg_ereport_full, pg_log};
use sift_pg_base::pg::externs::ParallelWorkerNumber;
use sift_pg_sys::pg::{
    self, Aggref, ArrayType, BufferUsage, FmgrInfo, IndexFetchTableData, IndexRuntimeKeyInfo, MinimalTupleData,
    ParallelContext, ScanKeyData, WalUsage,
};

const SK_ISNULL: c_int = 0x0001;
const SK_SEARCHARRAY: c_int = 0x0020;
const BT_EQUAL_STRATEGY_NUMBER: u16 = 3;
const INTERNALOID: u32 = 2281;
const FUNC_MAX_ARGS: usize = 100;

#[repr(C)]
struct CPwtScopeUsage {
    buffer: BufferUsage,
    wal: WalUsage,
}

#[inline]
fn tid_from_u64(address: u64) -> pg::ItemPointerData {
    let block = (address >> 16) as u32;
    let offset = (address & 0xFFFF) as u16;
    pg::ItemPointerData {
        ip_blkid: pg::BlockIdData { bi_hi: (block >> 16) as u16, bi_lo: block as u16 },
        ip_posid: offset,
    }
}

#[inline]
unsafe fn varlena_unpack(v: *const pg::varlena) -> (*const u8, usize) {
    unsafe {
        let b0 = *v.cast::<u8>();
        if (b0 & 0x01) != 0 {
            let total = usize::from(b0 >> 1);
            (v.cast::<u8>().add(1), total.saturating_sub(1))
        } else {
            let hdr = v.cast::<u32>().read_unaligned();
            let total = (hdr >> 2) as usize;
            (v.cast::<u8>().add(4), total.saturating_sub(4))
        }
    }
}

pub fn sift_pwt_log(level: c_int, message: *const c_char) {
    pg_log(level, unsafe { cstr_or_empty(message) });
}

pub fn sift_pwt_error(code: c_int, message: *const c_char, detail: *const c_char, hint: *const c_char) {
    let sqlstate = match code {
        1 => SqlState::new(b"58030"),
        2 => SqlState::new(b"08006"),
        3 => SqlState::new(b"22003"),
        _ => SqlState::new(b"54000"),
    };
    unsafe {
        let d = (!detail.is_null()).then(|| cstr_or_empty(detail));
        let h = (!hint.is_null()).then(|| cstr_or_empty(hint));
        pg_ereport_full(sqlstate, cstr_or_empty(message), d, h);
    }
}

pub fn sift_pwt_invariant(message: *const c_char) {
    pg_ereport(pg::ERROR, SqlState::new(b"XX000"), unsafe { cstr_or_empty(message) }, None);
}

pub fn sift_pwt_chunk(ctx: *mut ParallelContext, bytes: usize) {
    unsafe {
        let aligned = (bytes + 31) & !31;
        (*ctx).estimator.space_for_chunks = (*ctx).estimator.space_for_chunks.saturating_add(aligned);
    }
}

pub fn sift_pwt_keys(ctx: *mut ParallelContext, count: c_int) {
    unsafe {
        (*ctx).estimator.number_of_keys = (*ctx).estimator.number_of_keys.saturating_add(count as usize);
    }
}

pub const fn sift_pwt_usage_size() -> usize {
    size_of::<CPwtScopeUsage>()
}

pub fn sift_pwt_end(usage: *mut PwtScopeUsage) {
    unsafe {
        let idx = ParallelWorkerNumber as usize;
        let u = usage.cast::<CPwtScopeUsage>().add(idx);
        pg::InstrEndParallelQuery(&raw mut (*u).buffer, &raw mut (*u).wal);
    }
}

pub fn sift_pwt_accum(usage: *mut PwtScopeUsage, worker: usize) {
    unsafe {
        let u = usage.cast::<CPwtScopeUsage>().add(worker);
        pg::InstrAccumParallelQuery(&raw mut (*u).buffer, &raw mut (*u).wal);
    }
}

pub fn sift_pwt_type(oid: u32, flags: c_int, info: *mut FmgrInfo, ctx: *mut HostMemCtx, equality: bool, r: *mut u64) {
    unsafe {
        let te = pg::lookup_type_cache(oid, flags);
        let out = opt_slice_mut(r, 6);
        out[0] = u64::from((*te).cmp_proc);
        out[1] = u64::from((*te).eq_opr);
        out[2] = u64::from((*te).lt_opr);
        out[3] = u64::from((*te).gt_opr);
        out[4] = (&raw const (*te).cmp_proc_finfo) as usize as u64;
        out[5] = (&raw const (*te).hash_proc_finfo) as usize as u64;
        if !info.is_null() {
            let src = if equality { &raw mut (*te).eq_opr_finfo } else { &raw mut (*te).cmp_proc_finfo };
            pg::fmgr_info_copy(info, src, ctx.cast());
        }
    }
}

pub fn sift_pwt_bytes(data: *const u8, len: usize) -> u64 {
    unsafe {
        let total = 4 + len;
        let b = pg::palloc(total).cast::<u8>();
        opt_slice_mut(b, 4).copy_from_slice(&((total as u32) << 2).to_ne_bytes());
        if len > 0 && !data.is_null() {
            opt_slice_mut(b.add(4), len).copy_from_slice(opt_slice(data, len));
        }
        b as usize as u64
    }
}

pub fn sift_pwt_unpack(value: u64, r: *mut u64) {
    unsafe {
        let b = pg::pg_detoast_datum_packed(value as usize as *mut pg::varlena);
        let (ptr, len) = varlena_unpack(b);
        let out = opt_slice_mut(r, 2);
        out[0] = ptr as usize as u64;
        out[1] = len as u64;
    }
}

pub fn sift_pwt_copy(slot: *mut HostSlot, source: *mut HostSlot) {
    unsafe {
        let _ = pg::ExecCopySlot(slot.cast(), source.cast());
    }
}

pub fn sift_pwt_minimal(slot: *mut HostSlot) -> *mut MinimalTupleData {
    unsafe { pg::ExecCopySlotMinimalTuple(slot.cast()) }
}

pub fn sift_pwt_fetch(heap: *mut HostRel, slot: *mut HostSlot, address: u64, snap: *mut HostSnap) -> bool {
    unsafe {
        let mut tid = tid_from_u64(address);
        pg::table_tuple_fetch_row_version(heap.cast(), &raw mut tid, snap.cast(), slot.cast())
    }
}

pub fn sift_pwt_index_fetch(
    scan: *mut IndexFetchTableData,
    slot: *mut HostSlot,
    address: u64,
    snap: *mut HostSnap,
) -> bool {
    unsafe {
        let mut tid = tid_from_u64(address);
        let mut again = false;
        let mut dead = false;
        pg::table_index_fetch_tuple(scan, &raw mut tid, snap.cast(), slot.cast(), &raw mut again, &raw mut dead)
    }
}

pub fn sift_pwt_buffer_fetch(
    heap: *mut HostRel,
    slot: *mut HostSlot,
    address: u64,
    snap: *mut HostSnap,
    buffer: *mut i32,
    current: *mut u32,
) -> bool {
    unsafe {
        let tid = tid_from_u64(address);
        let block = (address >> 16) as u32;
        let off = (address & 0xFFFF) as u16;
        let tts = slot.cast::<pg::TupleTableSlot>();
        let tuple = &raw mut (*slot.cast::<pg::BufferHeapTupleTableSlot>()).base.tupdata;
        let mut visible = false;
        if block != *current {
            ((*(*tts).tts_ops).clear.unwrap_unchecked())(tts);
            *buffer = pg::ReleaseAndReadBuffer(*buffer, heap.cast(), block);
            *current = block;
        }
        pg::LockBuffer(*buffer, pg::BufferLockMode::BUFFER_LOCK_SHARE);
        let page = pg::BufferGetPage(*buffer).cast::<u8>();
        let pd_lower = usize::from((*page.cast::<pg::PageHeaderData>()).pd_lower);
        let hdr_sz = size_of::<pg::PageHeaderData>();
        let max_off = if pd_lower <= hdr_sz { 0 } else { ((pd_lower - hdr_sz) / size_of::<pg::ItemIdData>()) as u16 };
        if off >= 1 && off <= max_off {
            let item_bits =
                page.add(hdr_sz + usize::from(off - 1) * size_of::<pg::ItemIdData>()).cast::<u32>().read_unaligned();
            let lp_off = (item_bits & 0x7FFF) as usize;
            let lp_flags = (item_bits >> 15) & 0x3;
            let lp_len = item_bits >> 17;
            if lp_flags == 1 {
                (*tuple).t_self = tid;
                (*tuple).t_tableOid = (*heap.cast::<pg::RelationData>()).rd_id;
                (*tuple).t_data = page.add(lp_off).cast();
                (*tuple).t_len = lp_len;
                visible = pg::HeapTupleSatisfiesVisibility(tuple, snap.cast(), *buffer);
            }
        }
        pg::LockBuffer(*buffer, pg::BufferLockMode::BUFFER_LOCK_UNLOCK);
        if visible {
            let _ = pg::ExecStoreBufferHeapTuple(tuple, tts, *buffer);
        }
        visible
    }
}

pub fn sift_pwt_statistic(relid: u32, att: c_int, r: *mut u64) {
    unsafe {
        let tup =
            pg::SearchSysCache3(pg::SysCacheIdentifier::STATRELATTINH, relid as usize, (att as i16) as u16 as usize, 0);
        let out = opt_slice_mut(r, 2);
        out[0] = u64::from(!tup.is_null());
        if !tup.is_null() {
            let data = (*tup).t_data;
            let form = data.cast::<u8>().add(usize::from((*data).t_hoff)).cast::<pg::FormData_pg_statistic>();
            let nd = f64::from((*form).stadistinct);
            out[1] = nd.to_bits();
            pg::ReleaseSysCache(tup);
        }
    }
}

pub fn sift_pwt_index_att(indexid: u32, att: c_int) -> c_int {
    unsafe {
        let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::INDEXRELID, indexid as usize);
        let mut result = 0;
        if !tup.is_null() {
            let data = (*tup).t_data;
            let form = data.cast::<u8>().add(usize::from((*data).t_hoff)).cast::<pg::FormData_pg_index>();
            if att >= 1 && att <= c_int::from((*form).indnatts) {
                result = c_int::from(*(*form).indkey.values.as_ptr().add((att - 1) as usize));
            }
            pg::ReleaseSysCache(tup);
        }
        result
    }
}

pub fn sift_pwt_combinable(agg: *mut Aggref) -> bool {
    unsafe {
        let aggfnoid = (*agg).aggfnoid;
        let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::AGGFNOID, aggfnoid as usize);
        if tup.is_null() {
            pg_ereport(
                pg::ERROR,
                SqlState::new(b"XX000"),
                &format!("cache lookup failed for aggregate {aggfnoid}"),
                None,
            );
            return false;
        }
        let data = (*tup).t_data;
        let form = data.cast::<u8>().add(usize::from((*data).t_hoff)).cast::<pg::FormData_pg_aggregate>();
        let mut args = [0u32; FUNC_MAX_ARGS];
        let nargs = pg::get_aggregate_argtypes(agg, args.as_mut_ptr());
        let trans = pg::resolve_aggregate_transtype(aggfnoid, (*form).aggtranstype, args.as_mut_ptr(), nargs);
        let ok = (*form).aggcombinefn != 0
            && (trans != INTERNALOID || ((*form).aggserialfn != 0 && (*form).aggdeserialfn != 0));
        pg::ReleaseSysCache(tup);
        ok
    }
}

pub fn sift_pwt_search(key: *mut ScanKeyData, att: c_int, array: *mut ArrayType) {
    unsafe {
        let mut sk = sift_pg_base::zero::FromZeros::new_zeroed();
        let sk_ref: &mut ScanKeyData = &mut sk;
        sk_ref.sk_flags = SK_SEARCHARRAY;
        sk_ref.sk_attno = att as i16;
        sk_ref.sk_strategy = BT_EQUAL_STRATEGY_NUMBER;
        sk_ref.sk_argument = array as usize;
        *key = sk;
    }
}

pub fn sift_pwt_key_read(keys: *mut IndexRuntimeKeyInfo, idx: c_int, r: *mut u64) {
    unsafe {
        let info = &*keys.add(idx as usize);
        let key = &*info.scan_key;
        let mut len: i16 = 0;
        let mut byval = false;
        let typid = pg::exprType((*info.key_expr).expr.cast());
        pg::get_typlenbyval(typid, &raw mut len, &raw mut byval);
        let out = opt_slice_mut(r, 4);
        out[0] = key.sk_argument as u64;
        out[1] = u64::from((key.sk_flags & SK_ISNULL) != 0);
        out[2] = u64::from(byval);
        out[3] = i64::from(len) as u64;
    }
}

pub fn sift_pwt_key_set(keys: *mut IndexRuntimeKeyInfo, idx: c_int, value: u64, isnull: bool) {
    unsafe {
        let key = &mut *(*keys.add(idx as usize)).scan_key;
        key.sk_argument = value as usize;
        if isnull {
            key.sk_flags |= SK_ISNULL;
        } else {
            key.sk_flags &= !SK_ISNULL;
        }
    }
}

pub fn sift_pwt_rescan(state: *mut PgCustomScanState) {
    unsafe {
        let css = state.cast::<pg::CustomScanState>();
        let children = (*css).custom_ps;
        let n = if children.is_null() { 0 } else { sift_pg_sys::pg_list_len(children.cast()).max(0) as usize };
        for i in 0..n {
            if let Some(child) = sift_pg_base::pg::list_nth::<pg::PlanState>(children.cast(), i) {
                crate::host::sift_agg_rescan_child(&raw mut (*css).ss.ps, child);
            }
        }
        pg::ExecScanReScan(&raw mut (*css).ss);
    }
}

pub fn sift_pwt_progress(rel: *mut HostRel, limit: u64) {
    crate::host::sift_pwt_progress_enter(unsafe { rel.as_ref() }, limit);
}
