use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::Ordering;

use sift_abi::engine::SIFT_GOAL_BACKGROUND;
use sift_abi::handles::{SiftCZone, SiftDirSnapshot, SiftDirectoryData, SiftMetaPageData, SiftPageEdit};
use sift_abi::pg::{BLCKSZ, FIRST_NORMAL_XID, INVALID_BLOCK_NUMBER};
use sift_abi::{HostMaintOps, HostMemCtx, HostRel, HostWriteTarget};
use sift_f1_store::tomb_ops_records::CSiftTombAppend;
use sift_pg_base::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, SIFT_PAGE_DATA_OFFSET};
use sift_pg_base::abi::consts_shared::GENERIC_XLOG_FULL_IMAGE;
use sift_pg_base::abi::engine::CErrCtx;
use sift_pg_base::abi::shared_types::SiftSegEntry;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::{self, *};
use sift_pg_base::{counted_mut, slice_i32};
use sift_pg_col::host::types::{SiftColBatchC, SiftColSegmentC, StringInfoDataC};
use sift_pg_f1::abi::src::SiftF1SrcC;
use sift_pg_f1::store::host::*;

const SIFT_WAIT_TAIL_LOCK: u32 = 6;
const ERRCODE_INDEX_CORRUPTED: c_int = sift_f1_store::store_host_wire_types::make_sqlstate(*b"XX002") as c_int;
pub(crate) const ERRCODE_DATA_CORRUPTED: c_int =
    sift_f1_store::store_host_wire_types::make_sqlstate(*b"XX001") as c_int;
const ERRCODE_INTERNAL_ERROR: c_int = sift_f1_store::store_host_wire_types::make_sqlstate(*b"XX000") as c_int;
const ERRCODE_UNDEFINED_TABLE: c_int = sift_f1_store::store_host_wire_types::make_sqlstate(*b"42P01") as c_int;
const SIFT_STEP_DONE: c_int = 0;
const SIFT_PAGE_SPECIAL_OFFSET: u16 = (BLCKSZ - 16) as u16;
const SIFT_PT_FSM_META: u16 = 11;

#[repr(C)]
#[derive(Copy, Clone)]
struct HotLink {
    key: u64,
    pred: u64,
}
#[repr(C)]
struct SiftLaneData {
    head: u32,
    tail: u32,
    npages: u32,
}
#[repr(C)]
struct SiftWbufHeaderData {
    r#gen: u64,
    lanes: [SiftLaneData; 8],
}
#[repr(C)]
#[derive(Copy, Clone)]
struct PageEditBuf {
    buf: i32,
    page: *mut u8,
    before: *const u8,
    headlen: usize,
    rest: [u8; 200],
}
#[repr(C)]
struct PartRow {
    rsi: *mut ReturnSetInfo,
    v: [Datum; 14],
    nulls: [bool; 14],
}
#[repr(C)]
struct StatusRow {
    v: [Datum; 47],
    nulls: [bool; 47],
    derived_lag: *const c_char,
    check_derived_lag: bool,
}
#[repr(C)]
struct SiftDirChangeHead {
    func: extern "C-unwind" fn(*mut SiftMetaPageData, *mut SiftDirectoryData, *mut c_char, *mut RawVoid),
    arg: *mut RawVoid,
}
#[repr(C)]
struct SiftMaintOpsPrefix {
    _h: [*const u8; 4],
    _m0: [*const u8; 3],
    merge_next: Option<extern "C-unwind" fn(Relation, bool, c_int, bool, *mut u64) -> c_int>,
    _m1: [*const u8; 13],
    rewrite_due: Option<extern "C-unwind" fn(Relation) -> *const c_char>,
    _m2: *const u8,
    switched: Option<extern "C-unwind" fn(Relation)>,
    relocated: Option<extern "C-unwind" fn(Relation, u64, u64, u64)>,
}

unsafe extern "C-unwind" {
    static sift_maint_ring: BufferAccessStrategy;
    static mut sift_xlog_pages_written: u64;
    #[cfg(feature = "testing")]
    static sift_test_shrink_gate: bool;
    #[cfg(feature = "testing")]
    static sift_test_release_gate: bool;
    #[cfg(feature = "testing")]
    static sift_test_check_gate: bool;
    #[cfg(feature = "testing")]
    fn sift_test_wait(key: c_int);
    fn sift_page_edit_begin(e: *mut SiftPageEdit, buf: Buffer, headlen: usize);
    fn sift_page_edit_extra(e: *mut SiftPageEdit, off: usize, len: usize);
    fn sift_page_edit_end(rel: Relation, e: *mut SiftPageEdit, n: c_int);
}

sift_pg_base::sys::c_pg_callbacks! {
    [c] space_move_tramp(r: Option<PgRef<'_, RawVoid>>, wt: Option<PgRef<'_, RawVoid>>, a: Option<PgRef<'_, RawVoid>>) -> () => {
        sift_pg_f1::store::inspect_ops::sift_rs_f1_pg_cb(0, r, wt, a, 0, false);
    };
    [c] space_shift_tramp(r: Option<PgRef<'_, RawVoid>>, wt: Option<PgRef<'_, RawVoid>>, a: Option<PgRef<'_, RawVoid>>) -> () => {
        sift_pg_f1::store::inspect_ops::sift_rs_f1_pg_cb(1, r, wt, a, 0, false);
    };
    [c] space_shrink_tramp(r: Option<PgRef<'_, RawVoid>>, wt: Option<PgRef<'_, RawVoid>>, a: Option<PgRef<'_, RawVoid>>) -> () => {
        sift_pg_f1::store::inspect_ops::sift_rs_f1_pg_cb(2, r, wt, a, 0, false);
    };
    [c] space_chain_tramp(r: Option<PgRef<'_, RawVoid>>, wt: Option<PgRef<'_, RawVoid>>, a: Option<PgRef<'_, RawVoid>>) -> () => {
        sift_pg_f1::store::inspect_ops::sift_rs_f1_pg_cb(3, r, wt, a, 0, false);
    };
}

#[inline]
fn page_u16(page: &[u8; BLCKSZ], off: usize) -> u16 {
    u16::from_ne_bytes([page[off], page[off + 1]])
}

#[inline]
fn page_layout_ok(page: &[u8; BLCKSZ]) -> bool {
    let (lo, up, sp) = (page_u16(page, 12), page_u16(page, 14), page_u16(page, 16));
    sp == SIFT_PAGE_SPECIAL_OFFSET
        && lo >= SIFT_PAGE_DATA_OFFSET as u16
        && lo <= up
        && up <= sp
        && (up == sp || page_u16(page, BLCKSZ - 16) == SIFT_PT_FSM_META)
}

fn page_write_violation(before: &[u8; BLCKSZ], after: &[u8; BLCKSZ]) -> Option<&'static core::ffi::CStr> {
    if !page_layout_ok(after) {
        return Some(c"the page is not laid out as a page of the index");
    }
    if page_u16(after, 16) != page_u16(before, 16)
        || (page_u16(after, 14) != page_u16(before, 14) && page_u16(after, BLCKSZ - 16) != SIFT_PT_FSM_META)
    {
        return Some(c"the page's upper or special area moved");
    }
    (page_u16(after, 12) < SIFT_PAGE_DATA_OFFSET as u16).then_some(c"the page's data offset fell below the header")
}

sift_pg_base::pg_plain_fns! {
    fn_edit_begin_raw(ed: *mut PageEditBuf, buf: Buffer, before: *mut u8, headlen: usize) -> () => {
        sift_page_edit_begin(ed.cast(), buf, 0);
        (*ed).before = before;
        (*ed).headlen = headlen;
        copy_opt((*ed).page, before, headlen);
    };
    raise_damage(rel: *mut HostRel, code: c_int, m: *const c_char, d: *const c_char, h: *const c_char) -> () => {
        sift_pg_agg_plan_cold::plan::quarantine::orch::sift_damage_prepare();
        if errstart(ERROR as c_int, ptr::null()) {
            errcode(code);
            errmsg_internal(c"%s".as_ptr(), m);
            if !d.is_null() { errdetail(c"%s".as_ptr(), d); }
            if !h.is_null() { errhint_internal(c"%s".as_ptr(), h); }
            sift_pg_agg_plan_cold::plan::quarantine::pg::sift_damage_report(rel.as_ref());
            errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_report".as_ptr());
        }
    };
    raise_corrupt(rel: *mut HostRel, seg: Option<u64>, m: *const c_char) -> () => {
        sift_pg_agg_plan_cold::plan::quarantine::orch::sift_damage_prepare();
        if errstart(ERROR as c_int, ptr::null()) {
            errcode(ERRCODE_INDEX_CORRUPTED);
            let name = pg::RelationGetRelationName(rel.cast());
            match seg {
                Some(g) => errmsg_internal(c"sift index \"%s\" segment %llu is corrupted".as_ptr(), name, g),
                None => errmsg_internal(c"sift index \"%s\" is corrupted".as_ptr(), name),
            };
            errdetail(c"%s".as_ptr(), m);
            errhint_internal(c"REINDEX INDEX %s rebuilds it from the table.".as_ptr(), sift_pg_runtime::crt::host::memory_transactions::sift_index_ident(rel));
            sift_pg_agg_plan_cold::plan::quarantine::pg::sift_damage_report(rel.as_ref());
            errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_report".as_ptr());
        }
    };
}

sift_pg_base::pg_try_status_fns! {
    pub(crate) store_pg_interrupts(_a: &mut StoreInterrupts) => { pg::CHECK_FOR_INTERRUPTS(); };
    pub(crate) store_pg_blocks(a: &mut StoreBlocks) => { a.n0 = RelationGetNumberOfBlocks(a.p0.cast()); };
    pub(crate) store_pg_buffer(a: &mut StoreBuffer) => {
        let (rel, blk): (Relation, u32) = (a.p0.cast(), a.n0);
        let b: Buffer = if blk == INVALID_BLOCK_NUMBER { a.i1 as Buffer }
            else if a.i0 == 0 { ReadBuffer(rel, blk) }
            else if a.i0 == 1 { ReadBufferExtended(rel, ForkNumber::MAIN_FORKNUM, blk, ReadBufferMode::RBM_NORMAL, sift_maint_ring) }
            else if a.i0 == 2 { ReadBufferExtended(rel, ForkNumber::MAIN_FORKNUM, blk, ReadBufferMode::RBM_ZERO_AND_LOCK, sift_maint_ring) }
            else if a.i0 == 3 { ReadBufferExtended(rel, ForkNumber::MAIN_FORKNUM, blk, ReadBufferMode::RBM_NORMAL, ptr::null_mut()) }
            else { ReleaseAndReadBuffer(a.i1 as Buffer, rel, blk) };
        if a.n1 == 1 { LockBuffer(b, buf_lock_mode(BUFFER_LOCK_SHARE)); }
        else if a.n1 == 2 { LockBuffer(b, buf_lock_mode(BUFFER_LOCK_EXCLUSIVE)); }
        else if a.n1 == 3 { a.b0 = ConditionalLockBuffer(b); }
        (a.i0, a.p1, a.n2) = (i64::from(b), BufferGetPage(b), BufferGetBlockNumber(b));
    };
    pub(crate) store_pg_wal(a: &mut StoreWal) => {
        match a.n0 {
            0 => {
                let mut x = CSiftXlog::default();
                (x.index, x.state) = (a.p0, GenericXLogStart(a.p0.cast()).cast());
                *a.p1.cast::<CSiftXlog>() = x;
            }
            1 => {
                let (x, buf) = (&mut *a.p1.cast::<CSiftXlog>(), a.i0 as Buffer);
                let mut found = ptr::null_mut();
                for i in 0..(x.n.max(0) as usize) { if x.buf[i] == buf { found = x.page[i]; break; } }
                if found.is_null() {
                    let page = GenericXLogRegisterBuffer(x.state.cast(), buf, a.i1 as c_int);
                    let i = x.n as usize;
                    (x.buf[i], x.page[i], x.full[i], x.n) = (buf, page.cast(), (a.i1 as c_int & GENERIC_XLOG_FULL_IMAGE) != 0, x.n + 1);
                    found = page.cast();
                }
                a.p2 = found.cast();
            }
            2 => {
                let x = &mut *a.p1.cast::<CSiftXlog>();
                for i in 0..(x.n.max(0) as usize) {
                    let after = &*x.page[i].cast::<[u8; BLCKSZ]>();
                    let why = if x.full[i] { (!page_layout_ok(after)).then_some(c"the page built is not laid out as a page of the index") }
                        else { page_write_violation(&*BufferGetPage(x.buf[i]).cast::<[u8; BLCKSZ]>(), after) };
                    if let Some(why) = why {
                        GenericXLogAbort(x.state.cast());
                        x.state = ptr::null_mut();
                        if errstart(ERROR as c_int, ptr::null()) {
                            errcode(ERRCODE_INTERNAL_ERROR);
                            errmsg_internal(c"sift index \"%s\": a change of block %u was refused".as_ptr(), pg::RelationGetRelationName(x.index.cast()), BufferGetBlockNumber(x.buf[i]));
                            errdetail(c"%s.".as_ptr(), why.as_ptr());
                            errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_wal".as_ptr());
                        }
                    }
                }
                GenericXLogFinish(x.state.cast());
                sift_xlog_pages_written += x.n.max(0) as u64;
                x.state = ptr::null_mut();
            }
            3 => {
                let x = &mut *a.p1.cast::<CSiftXlog>();
                if !x.state.is_null() { GenericXLogAbort(x.state.cast()); x.state = ptr::null_mut(); }
            }
            4 => sift_pg_runtime::crt::host::misc::sift_log_pages(a.p0, a.p1.cast(), a.p2.cast(), a.i0 as c_int),
            5 => XLogFlush(if a.b0 { a.u0 } else { pg::GetXLogInsertEndRecPtr() }),
            6 => {
                let b = sift_pg_runtime::crt::host::memory_transactions::sift_extend_zeroed_to(a.p0.as_ref(), a.n1);
                (a.i0, a.p1) = (i64::from(b), BufferGetPage(b).cast());
            }
            7 => {
                let rel: Relation = a.p0.cast();
                if !a.b1 {
                    #[cfg(feature = "testing")]
                    if a.b0 { sift_pg_f1::store::upd::sift_store_space_test_point(3); }
                    RelationTruncate(rel, a.n1);
                }
                send_relcache_inval(MyDatabaseId, RelationGetRelid(rel));
            }
            8 => {
                let mut ed = [MaybeUninit::<PageEditBuf>::zeroed(); 3];
                let (mut cb, mut hb_b) = ([0u8; BLCKSZ], [0u8; BLCKSZ]);
                let (cur, nb, hb) = (a.i0 as Buffer, a.i1 as Buffer, a.i2 as Buffer);
                let hd = (&mut *BufferGetPage(hb).cast::<[u8; BLCKSZ]>())[SIFT_PAGE_DATA_OFFSET..].as_mut_ptr().cast::<SiftWbufHeaderData>();
                let fill: Option<extern "C-unwind" fn(*mut u8, *mut u8, *mut u8, *mut u8)> = (!a.p1.is_null()).then(|| fn_from_ptr(a.p1.cast()));
                fn_edit_begin_raw(ed[0].as_mut_ptr(), cur, cb.as_mut_ptr(), (*BufferGetPage(cur).cast::<PageHeaderData>()).pd_lower as usize);
                sift_page_edit_begin(ed[1].as_mut_ptr().cast(), nb, SIFT_PAGE_DATA_OFFSET);
                fn_edit_begin_raw(ed[2].as_mut_ptr(), hb, hb_b.as_mut_ptr(), (*BufferGetPage(hb).cast::<PageHeaderData>()).pd_lower as usize);
                let (e0, e1, e2) = ((*ed[0].as_ptr()).page, (*ed[1].as_ptr()).page, (*ed[2].as_ptr()).page);
                let nb_blk = BufferGetBlockNumber(nb);
                (&mut *e0.cast::<[u8; BLCKSZ]>())[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + 4].copy_from_slice(&nb_blk.to_ne_bytes());
                sift_pg_f1::lane::lane::sift_lane_init_page(e1, a.u0 as usize);
                (*hd).lanes[a.n1 as usize].tail = nb_blk;
                (*hd).lanes[a.n1 as usize].npages += 1;
                a.b0 = (*hd).lanes.iter().map(|l| l.npages).sum::<u32>() >= a.n2;
                if let Some(f) = fill { f(e0, e1, e2, a.p2.cast()); }
                sift_page_edit_end(a.p0.cast(), ed.as_mut_ptr().cast(), 3);
            }
            9 => {
                let mut ed = MaybeUninit::<PageEditBuf>::zeroed();
                sift_page_edit_begin(ed.as_mut_ptr().cast(), a.i0 as Buffer, SIFT_PAGE_DATA_OFFSET);
                sift_page_edit_extra(ed.as_mut_ptr().cast(), a.u0 as usize, a.u1 as usize);
                if a.u1 > 0 && !a.p1.is_null() {
                    let dst = (&mut *(*ed.as_ptr()).page.cast::<[u8; BLCKSZ]>())[a.u0 as usize..].as_mut_ptr();
                    copy_opt(a.p1.cast::<u8>(), dst, a.u1 as usize);
                }
                sift_page_edit_end(a.p0.cast(), ed.as_mut_ptr().cast(), 1);
            }
            10 => {
                let mut ed = [MaybeUninit::<PageEditBuf>::zeroed(); 2];
                sift_pg_f1::tomb::page_access::sift_tomb_edit(&*a.p1.cast::<CSiftTombAppend>(), PgRef::from_raw(a.p2.cast()).unwrap_unchecked(), &mut *ed.as_mut_ptr().cast::<SiftPageEdit>());
                sift_page_edit_end(a.p0.cast(), ed.as_mut_ptr().cast(), 2);
            }
            _ => {}
        }
    };
    pub(crate) store_pg_lock(a: &mut StoreLock) => {
        match a.n0 {
            0 => LockPage(a.p0.cast(), a.n1, if a.b0 { ExclusiveLock } else { ShareLock } as c_int),
            1 => a.b1 = ConditionalLockPage(a.p0.cast(), a.n1, if a.b0 { ExclusiveLock } else { ShareLock } as c_int),
            2 => a.b1 = ConditionalLockRelation(a.p0.cast(), a.i0 as c_int),
            3 => a.b1 = ConditionalLockRelationOid(a.n1, a.i0 as c_int),
            4 => sift_pg_runtime::crt::host::misc::sift_wait(SIFT_WAIT_TAIL_LOCK, a.i0),
            5 => a.n1 = sift_pg_runtime::crt::host::io_stream::sift_wt_reserve(a.p0.cast::<HostWriteTarget>().as_mut(), a.n2),
            6 => {
                let mut got = a.n0;
                a.n1 = sift_pg_runtime::crt::host::io_stream::sift_wt_reserve_below(a.p0.cast::<HostWriteTarget>().as_mut(), a.n2, a.n3, a.u0 as u32, Some(&mut got));
                a.n0 = got;
            }
            7 => { let mut ext = sift_pg_runtime::crt::verify::CExtent { start: a.n1, nblocks: a.n2 }; sift_pg_runtime::crt::host::io_stream::sift_wt_release(a.p0.cast(), &raw mut ext, 1); }
            8 => sift_pg_runtime::crt::host::io_stream::sift_wt_put_page(
                a.p0.cast::<HostWriteTarget>().as_mut(),
                a.n1,
                a.p1.cast::<[u8; BLCKSZ]>().as_ref(),
            ),
            9 => sift_pg_runtime::crt::host::io_stream::sift_wt_finish(a.p0.cast()),
            10 => sift_pg_runtime::crt::host::io_stream::sift_wt_publish(a.p0.cast(), a.p1),
            11 => a.p1 = sift_pg_runtime::crt::host::io_stream::sift_wt_begin(a.p0.cast(), a.n1 as c_int).cast(),
            12 => a.u0 = sift_pg_runtime::crt::horizon::sift_horizon(a.p0.cast()).value,
            13 => { let _ = sift_pg_runtime::crt::host::misc::sift_wal_snapshot_conflict(a.p0.cast(), a.n1, a.u0); }
            14 => a.u0 = GetTopFullTransactionId().value,
            15 => sift_pg_f1::store::host::sift_spool_rewind(a.p0.cast()),
            16 => sift_pg_f1::store::host::sift_spool_read(a.p0.cast(), a.p1.cast(), a.u0 as usize),
            _ => {}
        }
    };
    pub(crate) store_pg_tomb(a: &mut StoreTomb) => {
        match a.n0 {
            0 => {
                let slot = a.p0.cast::<*mut HTAB>();
                if (*slot).is_null() {
                    let mut ctl = zeroed_hashctl();
                    let cp = ctl.as_mut_ptr();
                    ((*cp).keysize, (*cp).entrysize, (*cp).hcxt) = (size_of::<u64>(), size_of::<HotLink>(), a.p1.cast());
                    *slot = hash_create(c"sift_table chain members".as_ptr(), 64, ctl.as_ptr(), (HASH_ELEM | HASH_BLOBS | HASH_CONTEXT) as c_int);
                }
                (*hash_search(*slot, (&raw const a.u0).cast(), HASHACTION::HASH_ENTER, ptr::null_mut()).cast::<HotLink>()).pred = a.u1;
            }
            1 => {
                let (hm, mut sc, mut n) = (a.p0.cast::<HTAB>(), zeroed_hash_seq(), 0u32);
                let cap = hash_get_num_entries(hm) as usize;
                let links = palloc(cap * size_of::<HotLink>()).cast::<HotLink>();
                let links_s = counted_mut(links, cap);
                hash_seq_init(sc.as_mut_ptr(), hm);
                loop {
                    let l = hash_seq_search(sc.as_mut_ptr()).cast::<HotLink>();
                    if l.is_null() { break; }
                    links_s[n as usize] = *l;
                    n += 1;
                }
                hash_destroy(hm);
                (a.p1, a.n1) = (links.cast(), n);
            }
            2 => a.p1 = if a.p1.is_null() { MemoryContextAllocHuge(a.p0.cast(), a.u0 as usize) } else { repalloc_huge(a.p1, a.u0 as usize) },
            _ => {}
        }
    };
    pub(crate) store_pg_transaction(a: &mut StoreTransaction) => {
        let xid = a.n1;
        if a.n0 == 0 {
            if xid < FIRST_NORMAL_XID { (a.b0, a.b1) = (xid != 0, xid != 0); }
            else {
                let lock = pg::xact_truncation_lock();
                LWLockAcquire(lock, LWLockMode::LW_SHARED);
                #[cfg(feature = "testing")]
                let test_ok = { let h = sift_pg_f1::tomb::tomb::sift_test_clog_horizon.load(Ordering::Relaxed); !(h != 0 && xid_precedes(xid, h as u32)) };
                #[cfg(not(feature = "testing"))]
                let test_ok = true;
                a.b0 = test_ok && !xid_precedes(xid, (*TransamVariables).oldestClogXid) && xid_precedes(xid, ReadNextFullTransactionId().value as u32);
                a.b1 = a.b0 && TransactionIdDidCommit(xid);
                LWLockRelease(lock);
            }
        } else {
            a.b0 = pg::global_vis_test_is_removable_xid((*a.p0.cast::<SnapshotData>()).vistest, xid);
        }
    };
    pub(crate) store_pg_callback(a: &mut StoreCallback) => {
        match a.n0 {
            5 => a.b0 = fn_from_ptr::<extern "C-unwind" fn(Relation, *const SiftSegEntry) -> bool>(a.p0.cast())(a.p1.cast(), a.p2.cast()),
            6 => a.b0 = fn_from_ptr::<extern "C-unwind" fn(Relation) -> bool>(a.p0.cast())(a.p1.cast()),
            7 => fn_from_ptr::<extern "C-unwind" fn(*mut u8, *mut u8, *mut u8)>(a.p0.cast())(a.p1.cast(), a.p2.cast(), a.p3.cast()),
            8 => a.b0 = if a.n1 > 1 { a.p1.is_null() || fn_from_ptr::<extern "C-unwind" fn(*mut u8, u32, *mut u8) -> bool>(a.p1.cast())(a.p2.cast(), a.n1, a.p3.cast()) }
                else { fn_from_ptr::<extern "C-unwind" fn(*mut u8, *mut u8) -> bool>(a.p0.cast())(a.p2.cast(), a.p3.cast()) },
            10 => a.b0 = fn_from_ptr::<extern "C-unwind" fn(*mut SiftMetaPageData, *mut u8) -> bool>(a.p0.cast())(a.p1.cast(), a.p2.cast()),
            11 => {
                sift_pg_f1::core::dirpart::sift_rs_dirpart_set_cur(a.p0.cast::<sift_pg_f1::core::dirpart::SiftDirPartsC>().as_mut());
                let chg = &*a.p1.cast::<SiftDirChangeHead>();
                let res = sift_pg_base::pg::pg_try_call(|| (chg.func)(a.p2.cast(), a.p3.cast(), a.p4.cast(), chg.arg));
                sift_pg_f1::core::dirpart::sift_rs_dirpart_set_cur(None);
                if let Err(e) = res { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e)); }
            }
            12 => a.b0 = fn_from_ptr::<extern "C-unwind" fn(u32, *const u8, *mut u8) -> bool>(a.p0.cast())(a.n1, a.p1.cast(), a.p2.cast()),
            13 => {
                let fns: [*mut u8; 4] = [space_move_tramp as *mut u8, space_shift_tramp as *mut u8, space_shrink_tramp as *mut u8, space_chain_tramp as *mut u8];
                a.b0 = sift_pg_bm25::planner_maintenance::exports::bm25_run_step(&*a.p0.cast(), false, fn_from_ptr(fns[(a.n1 & 3) as usize]), a.p1) == SIFT_STEP_DONE;
            }
            _ => {}
        }
    };
    pub(crate) store_pg_report(a: &mut StoreReport) => {
        let (rel, m, d, h): (Relation, *const c_char, *const c_char, *const c_char) = (a.p0.cast(), a.p1, a.p2, a.p3);
        match a.n0 {
            0 => raise_damage(a.p0, ERRCODE_DATA_CORRUPTED, m, d, ptr::null()),
            1 => raise_damage(a.p0, ERRCODE_INDEX_CORRUPTED, m, d, h),
            2 => raise_corrupt(a.p0, Some(a.u0), m),
            3 => raise_corrupt(a.p0, None, m),
            4 => if errstart(a.i0 as c_int, ptr::null()) {
                if a.n1 != 0 { errcode(a.n1 as c_int); }
                errmsg_internal(c"%s".as_ptr(), m);
                if !d.is_null() { errdetail(c"%s".as_ptr(), d); }
                if !h.is_null() { errhint_internal(c"%s".as_ptr(), h); }
                errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_report".as_ptr());
            },
            5 => a.p1 = quote_literal_cstr(sift_pg_runtime::crt::host::memory_transactions::sift_index_ident(a.p0)),
            6 => a.p1 = quote_qualified_identifier(get_namespace_name((*(*rel).rd_rel).relnamespace), pg::RelationGetRelationName(rel)),
            _ => {}
        }
    };
    pub(crate) store_pg_gate(_a: &mut StoreGate) => {
        #[cfg(feature = "testing")]
        match _a.n0 {
            0 => if sift_test_shrink_gate { sift_test_wait(3); },
            1 => if _a.b0 && sift_test_release_gate { sift_test_wait(6); },
            2 => sift_pg_base::pg::externs::sift_test_phase_wait(if _a.n1 == 0 { 7 } else { 47 }),
            3 => if errstart(pg::LOG as c_int, ptr::null()) {
                errmsg_internal(c"sift tomb rewrite: exclusive hold %lld us, %u entries appended meanwhile, %llu kept".as_ptr(), _a.i0, _a.n1, _a.u0);
                errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_gate".as_ptr());
            },
            4 => sift_pg_f1::store::upd::sift_store_dir_test_enter(),
            5 => sift_pg_f1::store::directory_exports::sift_store_dir_test_point(_a.b0),
            6 => sift_pg_f1::store::directory_exports::sift_store_dir_test_chain_point(),
            7 => sift_pg_f1::store::directory_exports::sift_store_dir_test_leave(_a.b0),
            _ => {}
        }
    };
    pub(crate) store_pg_bitmap(a: &mut StoreBitmap) => {
        match a.n0 {
            2 => {
                a.p2 = RegisterSnapshot(GetTransactionSnapshot()).cast();
                a.p3 = sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create(CurrentMemoryContext.cast(), a.p0.cast());
            }
            3 => a.b0 = sift_pg_runtime::crt::host::memory_transactions::sift_check_step(a.p0.cast(), a.u0, fn_from_ptr(a.p1.cast()), a.p2),
            4 => fn_from_ptr::<extern "C-unwind" fn(*mut u8)>(a.p0.cast())(a.p1.cast()),
            5 => a.b0 = fn_from_ptr::<extern "C-unwind" fn(*mut u8, *mut u8) -> bool>(a.p0.cast())(a.p1.cast(), a.p2.cast()),
            6 => { let ctx = a.p0.cast::<CErrCtx>(); ((*ctx).segment, (*ctx).segmented) = (a.u0, true); }
            7 => (*a.p0.cast::<CErrCtx>()).segmented = false,
            8 => { #[cfg(feature = "testing")] if sift_test_check_gate { sift_test_wait(a.i0 as c_int); } }
            9 => {
                #[cfg(feature = "testing")]
                sift_pg_runtime::crt::test::mem_leak::sift_mem_assert_within(a.p0.cast());
            }
            _ => {}
        }
    };
    pub(crate) store_pg_catalog(a: &mut StoreCatalog) => {
        match a.n0 {
            0 => {
                let tp = SearchSysCache1(SysCacheIdentifier::RELOID, ObjectIdGetDatum(a.n1));
                a.b0 = !tp.is_null();
                if !tp.is_null() {
                    let cls = GETSTRUCT::<FormData_pg_class>(tp);
                    (a.i0, a.i1) = (i64::from((*cls).relpages), i64::from((*cls).reltuples.to_bits()));
                    ReleaseSysCache(tp);
                }
            }
            1 => a.p2 = AllocSetContextCreateInternal(a.p0.cast(), a.p1.cast(), ALLOCSET_SMALL_MINSIZE as usize, ALLOCSET_SMALL_INITSIZE as usize, ALLOCSET_SMALL_MAXSIZE as usize).cast(),
            2 => sift_pg_f1::leaf::segment_exports::sift_cseg_decode_unit_leaves(a.p0.cast::<SiftColSegmentC>().as_ref(), a.n1, a.p1.cast(), a.p2.cast::<SiftColBatchC>().as_mut()),
            3 => sift_pg_f1::leaf::segment_exports::sift_cseg_zone(a.p0.cast::<SiftColSegmentC>().as_ref(), a.i0 as c_int, a.n1, a.p1.cast::<SiftCZone>().as_mut()),
            4 => a.p2 = sift_pg_f1::leaf::segment_exports::sift_cseg_open(a.p0.cast::<HostRel>().as_ref(), a.p1.cast::<SiftSegEntry>().as_ref(), a.p3.cast::<HostMemCtx>().as_ref()).cast(),
            5 => sift_pg_f1::leaf::write_buffer_exports::sift_cwbuf_summary(&*a.p0.cast::<HostRel>(), &*a.p1.cast(), Some(&mut a.u0), Some(&mut a.u1)),
            6 => if a.b0 { sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_stats_snap(&*a.p0.cast(), &*a.p1.cast::<SiftDirSnapshot>(), &mut *a.p2.cast()); }
                else if a.b1 { sift_pg_bm25::planner_maintenance::exports_plan::sift_bm25_stats(&*a.p0.cast(), &mut *a.p2.cast()); }
                else { sift_pg_f1::maint::maintenance_exports::sift_col_stats(a.p0.cast(), a.p2.cast()); },
            7 => sift_pg_f1::dml::core_fetch::sift_tbl_refresh(&*a.p0.cast(), &*a.p1.cast()),
            8 => sift_pg_f1::dml::core_fetch::sift_tbl_refresh_full(&*a.p0.cast(), &*a.p1.cast()),
            10 => a.p1 = sift_pg_f1::dml::scan::exec::sift_tbl_chains(&*a.p0.cast()).cast_mut(),
            11 => sift_pg_f1::dml::vac_exec::sift_tbl_maintain(&*a.p0.cast(), a.b0, a.b1, &mut *a.p1.cast()),
            12 => {
                if a.b0 {
                    let tp = SearchSysCache1(SysCacheIdentifier::RELOID, ObjectIdGetDatum(a.n2));
                    if tp.is_null() {
                        if errstart(ERROR as c_int, ptr::null()) {
                            errcode(ERRCODE_UNDEFINED_TABLE);
                            errmsg_internal(c"could not open relation with OID %u".as_ptr(), a.n2);
                            errfinish(c"f1_store_pg.rs".as_ptr(), line!() as c_int, c"store_pg_catalog".as_ptr());
                        }
                    } else { ReleaseSysCache(tp); }
                }
                a.p1 = index_open(a.n2, a.i0 as c_int).cast();
            }
            13 => index_close(a.p0.cast(), a.i0 as c_int),
            14 => sift_pg_f1::maint::maintenance_exports::sift_col_reads_flush(&*a.p0.cast()),
            15 => a.b0 = sift_pg_f1::maint::maintenance_exports::sift_col_promote_tick(&*a.p0.cast()),
            16 => a.b0 = sift_pg_f1::maint::maintenance_exports::sift_col_fold_tick(&*a.p0.cast()),
            17 => {
                let meta = sift_pg_col::am::index_api::sift_col_index_defs(a.p0.cast());
                a.i1 = -1;
                for (i, c) in slice_i32((*meta).cols, (*meta).ncols).iter().enumerate() {
                    if i32::from(c.attno) == (a.i0 as c_int) + 1 && c.parent < 0 { a.i1 = i as i64; break; }
                }
            }
            18 => {
                let rel = &*a.p0.cast::<HostRel>();
                a.p1 = sift_pg_f1::leaf::reader_vtables::sift_f1_idx_layout(rel).cast();
                sift_pg_f1::leaf::reader_vtables::sift_f1_idx_stats(rel, &mut *a.p2.cast());
                a.p3 = sift_pg_f1::root::rel_cache_api::sift_col_zones(rel, false).cast_mut();
            }
            19 => a.p1 = sift_pg_col::am::index_api::sift_col_rel(a.p0.cast()),
            22 => a.n1 = u32::from(sift_pg_runtime::crt::host::io_meta::sift_meta_resolve_major(a.p0.cast::<HostRel>().as_ref())),
            _ => {}
        }
    };
    pub(crate) store_pg_column(a: &mut StoreColumn) => {
        match a.n0 {
            0 => a.u0 = PointerGetDatum(cstring_to_text(a.p0.cast())) as u64,
            1 => { let r = &*a.p0.cast::<PartRow>(); tuplestore_putvalues((*r.rsi).setResult, (*r.rsi).setDesc, r.v.as_ptr(), r.nulls.as_ptr()); }
            2 => if a.i2 > 0 { let r = &mut *a.p0.cast::<StatusRow>(); let c = a.i0 as usize; (r.v[c], r.nulls[c]) = (sift_pg_runtime::crt::host::sql::sift_api_percent(a.i1.max(0) as u64, a.i2 as u64), false); },
            3 => a.p2 = sift_pg_runtime::maint::core_ops_req::sift_mops_open_maintain(a.p0.cast::<HostMaintOps>().as_ref(), a.n2),
            4 => a.b0 = sift_pg_runtime::maint::core::sift_maint_lock(a.p1.cast::<HostRel>().as_ref(), a.b0),
            5 => a.b0 = (*a.p0.cast::<SiftMaintOpsPrefix>()).rewrite_due.is_some_and(|f| !f(a.p1.cast()).is_null()),
            6 => { let mut busy = 0u64; a.b0 = (*a.p0.cast::<SiftMaintOpsPrefix>()).merge_next.unwrap_unchecked()(a.p1.cast(), false, SIFT_GOAL_BACKGROUND, true, &raw mut busy) == SIFT_STEP_DONE; }
            7 => sift_pg_runtime::maint::vacuum::sift_mops_reclaim_space(a.p0.cast::<HostMaintOps>().as_ref(), a.p1.cast::<HostRel>().as_ref(), pg::DEBUG1 as c_int),
            8 => sift_pg_runtime::crt::host::worker_par::sift_worker_ok(a.p1.cast(), a.n2 as c_int, a.i0),
            9 => sift_pg_runtime::crt::host::sql::sift_inspect_maintain_table_acl(a.p1.cast::<HostRel>().as_ref()),
            10 => a.p2 = sift_pg_runtime::crt::host::memory_transactions::sift_mem_allocset_create(a.p0.cast(), a.p1.cast()).cast(),
            12 => { let seg = a.p0.cast::<SiftColSegmentC>().as_ref(); a.p2 = if sift_pg_f1::leaf::segment_exports::sift_cseg_net_due(seg) { sift_pg_f1::leaf::segment_exports::sift_cseg_net_build(seg).cast() } else { ptr::null_mut() }; }
            13 => { let mut nx = 0 as c_int; a.u0 = sift_pg_f1::maint::fold_hooks::sift_col_net_write(PgRef::from_raw(a.p1.cast()), &*a.p0.cast::<SiftColSegmentC>(), &*a.p2.cast::<SiftSegEntry>(), &mut *a.p3.cast::<StringInfoDataC>(), &mut nx); }
            14 => { let s = &mut *a.p0.cast::<SiftF1SrcC<'_>>(); (s.rd_ops().vet)(PgRef::from_raw(s.src_raw().cast()).unwrap_unchecked(), &s.unit, PgRef::from_raw(a.p1.cast())); }
            15 => {
                let (s, tag) = (&*a.p0.cast::<SiftF1SrcC<'_>>(), a.p1.cast::<u64>());
                if s.hot_raw().is_null() { a.p2 = tag.cast(); } else {
                    let hot_ref = &*s.hot_raw().cast();
                    for (dst, &src) in counted_mut(a.p3.cast::<u64>(), a.i0).iter_mut().zip(slice_i32(tag, a.i0 as i32)) {
                        let mut cur = src;
                        while sift_pg_f1::tomb::entry::sift_tomb_hot_pred(hot_ref, cur, &mut cur) {}
                        *dst = cur;
                    }
                    a.p2 = a.p3;
                }
            }
            16 => { let s = &*a.p0.cast::<SiftF1SrcC<'_>>(); a.b0 = s.bridge_raw().is_null() || s.rd_ops().unit_bridge.is_none_or(|f| f(PgRef::from_raw(s.src_raw().cast()).unwrap_unchecked(), &s.unit, s.bridge_raw().as_ref())); }
            18 => if !a.p0.is_null() {
                let ops = &*a.p0.cast::<SiftMaintOpsPrefix>();
                if a.n1 == 0 { if let Some(f) = ops.relocated { f(a.p1.cast(), a.u0, a.u1, a.u2); } }
                else if a.n1 == 1 { if let Some(f) = ops.switched { f(a.p1.cast()); } }
            },
            19 => {
                let tp = SearchSysCache1(SysCacheIdentifier::RELOID, ObjectIdGetDatum(a.n1));
                a.b0 = if !tp.is_null() { let am = (*GETSTRUCT::<FormData_pg_class>(tp)).relam; ReleaseSysCache(tp); am == (*sift_pg_runtime::crt::catalog_callbacks::sift_catalog()).tbl_am } else { false };
            }
            _ => {}
        }
    };
}
