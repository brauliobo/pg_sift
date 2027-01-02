use crate::abi::spec::CSiftAggSpec;
use crate::abi::vec::{CSiftRadixShape, PG_MAX_ALLOC_SIZE};
use crate::c::sift_host_limit_get;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::hash::salted::CSiftSaltedHT;
use crate::pg::externs::CurrentMemoryContext;
use crate::win::partsort::CSiftAggSource;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg;

const FIRST_MAX_COLS: usize = 32;

#[repr(C)]
struct FirstPgState {
    desc: pg::TupleDesc,
    hashfn: [pg::FmgrInfo; FIRST_MAX_COLS],
    eqfn: [pg::FmgrInfo; FIRST_MAX_COLS],
    ss: [pg::SortSupportData; FIRST_MAX_COLS],
    held: *mut pg::TupleTableSlot,
    spilled: *mut pg::TupleTableSlot,
    sdesc: pg::TupleDesc,
    sput: *mut pg::TupleTableSlot,
    sget: *mut pg::TupleTableSlot,
    row_cx: pg::MemoryContext,
}

sift_pg_base::pg_extern! {
    pub(super) fn PrefetchBuffer(reln: *mut sift_abi::HostRel, forknum: c_int, blocknum: u32);
}

#[inline]
unsafe fn raise_if_err(st: SiftStatus, eb: &SiftErrBuf) {
    if st != SiftStatus::Ok {
        unsafe { sift_pg_base::pg::externs::sift_pg_raise_status(core::ptr::null_mut(), st, eb) }
    }
}

unsafe extern "C" fn r3_own_flush(
    sh: *const CSiftRadixShape,
    ht: *const CSiftSaltedHT,
    _b: *mut c_void,
    p: *mut c_void,
    a: *mut c_void,
) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { crate::spill::group::sift_rs_group_own_flush(sh.cast(), ht.cast(), p, a, &mut eb) };
    unsafe { raise_if_err(st, &eb) };
}

unsafe extern "C" fn r3_own_merge(sh: *const CSiftRadixShape, m: *mut c_void, rec: *const u8) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { crate::spill::group::sift_rs_group_own_merge(sh.cast(), m.cast(), rec, &mut eb) };
    unsafe { raise_if_err(st, &eb) };
}

unsafe extern "C" fn r3_own_begin(sh: *const CSiftRadixShape) {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { crate::spill::group::sift_rs_group_own_begin(sh.as_ref(), Some(&mut eb)) };
    unsafe { raise_if_err(st, &eb) };
}

unsafe extern "C" fn r3_own_held(sh: *const CSiftRadixShape) -> u64 {
    unsafe { crate::spill::group::sift_rs_group_own_held(sh.as_ref()) }
}

pub(super) unsafe fn sift_leaf_spill_limit() -> u64 {
    (unsafe { sift_host_limit_get(c"max_wide_alloc_bytes".as_ptr(), PG_MAX_ALLOC_SIZE as i64) } as u64) / 2
}

pub(super) unsafe fn sift_leaf_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    unsafe { (*snap.cast::<pg::SnapshotData>()).snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC }
}

pub(super) unsafe fn sift_leaf_prefetch(heap: *mut u8, limit: i32) -> i32 {
    unsafe {
        let rel = heap.cast::<pg::RelationData>();
        if (*(*rel).rd_rel).relam == pg::HEAP_TABLE_AM_OID { limit.min(pg::effective_io_concurrency) } else { 0 }
    }
}

pub(crate) unsafe fn sift_leaf_store(tuple: *const u8, slot: *mut sift_abi::HostSlot) {
    unsafe {
        pg::ExecStoreMinimalTuple(tuple.cast::<pg::MinimalTupleData>().cast_mut(), slot.cast(), false);
    }
}

pub(super) unsafe fn sift_leaf_outer(ec: *mut u8, slot: *mut u8) {
    unsafe {
        (*ec.cast::<pg::ExprContext>()).ecxt_outertuple = slot.cast();
    }
}

pub(crate) unsafe fn sift_leaf_int_key(typ: u32, val: i64) -> u64 {
    match typ {
        BOOLOID => u64::from(val != 0),
        INT2OID => u64::from((val as i16) as u16),
        INT4OID | DATEOID => u64::from((val as i32) as u32),
        _ => val as u64,
    }
}

pub(super) unsafe fn sift_leaf_first_bytes(cx: *mut u8, slot: *mut u8) -> u64 {
    unsafe {
        let natts = (*(*slot.cast::<pg::TupleTableSlot>()).tts_tupleDescriptor).natts as usize;
        let alloc = pg::MemoryContextMemAllocated(cx.cast(), false);
        (alloc + natts * size_of::<pg::Datum>() + size_of::<pg::MinimalTupleData>()) as u64
    }
}

pub(crate) unsafe fn sift_leaf_reset_row(ps: *mut u8) {
    unsafe {
        pg::MemoryContextReset((*ps.cast::<FirstPgState>()).row_cx);
    }
}

pub(crate) unsafe fn sift_leaf_first_free(ps: *mut u8) {
    unsafe {
        let s = ps.cast::<FirstPgState>();
        pg::ExecDropSingleTupleTableSlot((*s).held);
        pg::ExecDropSingleTupleTableSlot((*s).spilled);
        pg::ExecDropSingleTupleTableSlot((*s).sput);
        pg::ExecDropSingleTupleTableSlot((*s).sget);
        pg::FreeTupleDesc((*s).sdesc);
        pg::MemoryContextDelete((*s).row_cx);
        pg::pfree(ps.cast());
    }
}

pub(crate) unsafe fn sift_leaf_source_close(source: *mut u8) {
    unsafe {
        let s = source.cast::<CSiftAggSource>();
        if let Some(close) = (*s).close {
            close(s);
        }
    }
}

pub(super) unsafe fn sift_leaf_hash_slot(h: *mut u8, tup: *mut u8) -> *mut u8 {
    unsafe {
        let hash = &*h.cast::<crate::two::hash::CTwoHash>();
        pg::ExecStoreMinimalTuple(tup.cast(), hash.slot.cast(), false).cast()
    }
}

pub(super) unsafe fn sift_leaf_install(set: *mut u8) {
    unsafe {
        let s = &mut *set.cast::<CAggSet>();
        s.shape.flush = r3_own_flush as *const c_void;
        s.shape.merge_rec = r3_own_merge as *const c_void;
        s.shape.part_begin = r3_own_begin as *const c_void;
        s.shape.held = r3_own_held as *const c_void;
    }
}

pub(crate) unsafe fn sift_leaf_text(
    datum: u64,
    ptr: *mut *const u8,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            let t = pg::pg_detoast_datum_packed(datum as usize as *mut pg::varlena);
            *ptr = pg::VARDATA_ANY(t.cast()).cast();
            *len = pg::VARSIZE_ANY_EXHDR(t.cast()) as u32;
        })
    }
}

pub(super) unsafe fn sift_leaf_nvec(spec: *const u8) -> i32 {
    unsafe { (*spec.cast::<CSiftAggSpec>()).vectors() as i32 }
}

pub(super) unsafe fn sift_leaf_bytes(set: *const u8) -> u64 {
    unsafe { crate::group::summary::set_bytes(&*set.cast::<CAggSet>()) }
}

pub(super) unsafe fn sift_leaf_needs_check(
    g: *const u8,
    set: *const u8,
    bytes: u64,
    near_limit: bool,
    cap: u16,
) -> bool {
    unsafe {
        let g = &*g.cast::<CSiftAggGroup>();
        let s = &*set.cast::<CAggSet>();
        let locked = s.ht.lock_at() != 0 && !s.frozen && s.ht.count() >= s.ht.lock_at();
        let near = !s.frozen && !locked && s.ht.count() + u32::from(cap) > s.ht.grow_at();
        crate::group::summary::set_bytes(s) != bytes || (!near_limit && near) || (g.spilled && near)
    }
}

pub(crate) fn try_pg<T>(call: impl FnOnce() -> T) -> Result<T, sift_host::SiftError> {
    unsafe {
        let saved = CurrentMemoryContext;
        let result = crate::abi::pg_leaves::c_try(call);
        CurrentMemoryContext = saved;
        result
    }
}
