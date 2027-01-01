use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::root::journal::prims::{sift_f2s3_jrnl_test_add, sift_f2s3_jrnl_visit};
use crate::guard::run_ffi;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::dirty::{JournalMapSpec, MAP_SPECS_MAX, MapSpecSet};
use sift_f2_wire::key_journal::read::Cache as JrnlShmCache;
use sift_pg_sys::pg::HeapTupleData;
const SIFT_KJ_SHM_SLOTS: usize = 256;
use crate::abi::consts::PG_CACHE_LINE_SIZE;
use sift_pg_base::abi::consts::DEPENDENCY_NORMAL;
#[repr(C, align(128))]
struct SiftJrnlShmSlot {
    seq: AtomicU64,
    locator: CRelFileLocator,
    lineage: u64,
    max_xid: u32,
    max_trim: u32,
    attrs: u64,
}
#[repr(C)]
struct SiftJrnlShmTable {
    slots: [SiftJrnlShmSlot; SIFT_KJ_SHM_SLOTS],
}
use crate::abi::pg_types::CDependEdge;
static JL_TEST_HEAP_FETCHES: AtomicU64 = AtomicU64::new(0);
static JL_TEST_MAP_HASHES: AtomicU64 = AtomicU64::new(0);
static JRNL_TEST_SLOT_PROBES: AtomicU64 = AtomicU64::new(0);
pub(crate) fn jrnl_test_add_rs(tag: c_int, delta: u64) {
    match tag {
        0 => {
            JRNL_TEST_SLOT_PROBES.fetch_add(delta, Ordering::Relaxed);
        }
        1 => {
            JL_TEST_HEAP_FETCHES.fetch_add(delta, Ordering::Relaxed);
        }
        2 => {
            JL_TEST_MAP_HASHES.fetch_add(delta, Ordering::Relaxed);
        }
        _ => {}
    }
}
pub extern "C" fn sift_f2s3_jrnl_test_read_rs(which: c_int, reset: bool) -> i64 {
    let val = match which {
        0 => {
            if reset {
                JRNL_TEST_SLOT_PROBES.swap(0, Ordering::Relaxed)
            } else {
                JRNL_TEST_SLOT_PROBES.load(Ordering::Relaxed)
            }
        }
        1 => {
            let v = JL_TEST_HEAP_FETCHES.load(Ordering::Relaxed);
            if reset {
                JL_TEST_HEAP_FETCHES.store(0, Ordering::Relaxed);
                JL_TEST_MAP_HASHES.store(0, Ordering::Relaxed);
            }
            v
        }
        _ => {
            let v = JL_TEST_MAP_HASHES.load(Ordering::Relaxed);
            if reset {
                JL_TEST_HEAP_FETCHES.store(0, Ordering::Relaxed);
                JL_TEST_MAP_HASHES.store(0, Ordering::Relaxed);
            }
            v
        }
    };
    val as i64
}
static JRNL_SHM: AtomicPtr<SiftJrnlShmTable> = AtomicPtr::new(ptr::null_mut());
static JRNL_SHM_TRIED: AtomicBool = AtomicBool::new(false);
const _: () = assert!(PG_CACHE_LINE_SIZE == align_of::<SiftJrnlShmTable>());
fn hash_locator(loc: &CRelFileLocator) -> usize {
    let mut h = u64::from(loc.spc_oid).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(loc.db_oid).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ u64::from(loc.rel_number).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 30;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 27;
    (h as usize) & (SIFT_KJ_SHM_SLOTS - 1)
}
pub unsafe extern "C" fn sift_f2s3_jrnl_shm_init_rs(ptr: *mut c_void) {
    unsafe {
        sift_f2s3_jrnl_visit(24, 1);
        let t = ptr.map_addr(|addr| addr.next_multiple_of(PG_CACHE_LINE_SIZE));
        sift_pg_base::guard::opt_slice_mut(t.cast::<u8>(), size_of::<SiftJrnlShmTable>()).fill(0);
    }
}
fn jrnl_shm_slot(loc: &CRelFileLocator) -> *mut SiftJrnlShmSlot {
    unsafe {
        if !JRNL_SHM_TRIED.load(Ordering::Acquire) {
            let mut raw = ptr::null_mut();
            let bytes = size_of::<SiftJrnlShmTable>() + PG_CACHE_LINE_SIZE;
            if sift_jrnl_shm(bytes, &mut raw) {
                JRNL_SHM_TRIED.store(true, Ordering::Release);
                if !raw.is_null() {
                    JRNL_SHM.store(
                        raw.map_addr(|addr| addr.next_multiple_of(PG_CACHE_LINE_SIZE)).cast(),
                        Ordering::Release,
                    );
                }
            }
        }
        let tbl = JRNL_SHM.load(Ordering::Acquire);
        if tbl.is_null() {
            return ptr::null_mut();
        }
        let idx = hash_locator(loc);
        (&raw mut (*tbl).slots[idx])
    }
}
unsafe fn rel_locator(index: &HostRel, in_rec_out: &mut bool) -> CRelFileLocator {
    unsafe {
        *in_rec_out = crate::pg::externs::sift_r3_host_recovery_in_progress();
        sift_pg_base::pg::RelFields::locator(index)
    }
}
pub unsafe fn sift_f2s3_jrnl_shm_lookup(
    index: &HostRel,
    lineage: u64,
    out: &mut JrnlShmCache,
    seq_out: &mut u64,
    can_publish: &mut bool,
) -> bool {
    unsafe {
        *seq_out = 0;
        *can_publish = false;
        let mut in_rec = false;
        let loc_rel = rel_locator(index, &mut in_rec);
        if in_rec {
            return false;
        }
        let slot = jrnl_shm_slot(&loc_rel);
        if slot.is_null() {
            return false;
        }
        let s1 = (*slot).seq.load(Ordering::Relaxed);
        if (s1 & 1) != 0 {
            return false;
        }
        fence(Ordering::Acquire);
        let loc = ptr::read_volatile(&raw const (*slot).locator);
        let lin = ptr::read_volatile(&raw const (*slot).lineage);
        let val = JrnlShmCache {
            max_xid: ptr::read_volatile(&raw const (*slot).max_xid),
            max_trim: ptr::read_volatile(&raw const (*slot).max_trim),
            attrs: ptr::read_volatile(&raw const (*slot).attrs),
        };
        fence(Ordering::Acquire);
        let s2 = (*slot).seq.load(Ordering::Relaxed);
        if s1 != s2 {
            return false;
        }
        *seq_out = s1;
        *can_publish = true;
        if lin == lineage
            && loc.spc_oid == loc_rel.spc_oid
            && loc.db_oid == loc_rel.db_oid
            && loc.rel_number == loc_rel.rel_number
        {
            *out = val;
            return true;
        }
        false
    }
}
pub unsafe fn sift_f2s3_jrnl_shm_publish(index: &HostRel, lineage: u64, seq0: u64, val: &JrnlShmCache) {
    unsafe {
        let mut in_rec = false;
        let loc_rel = rel_locator(index, &mut in_rec);
        if in_rec || (seq0 & 1) != 0 {
            return;
        }
        let slot = jrnl_shm_slot(&loc_rel);
        if slot.is_null() {
            return;
        }
        if (*slot).seq.compare_exchange(seq0, seq0 + 1, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        ptr::write_volatile(&raw mut (*slot).locator, loc_rel);
        ptr::write_volatile(&raw mut (*slot).lineage, lineage);
        ptr::write_volatile(&raw mut (*slot).max_xid, val.max_xid);
        ptr::write_volatile(&raw mut (*slot).max_trim, val.max_trim);
        ptr::write_volatile(&raw mut (*slot).attrs, val.attrs);
        fence(Ordering::Release);
        (*slot).seq.store(seq0 + 2, Ordering::Release);
    }
}
pub(crate) unsafe fn sift_f2s3_jrnl_shm_inval_rs(loc: &CRelFileLocator) {
    unsafe {
        sift_f2s3_jrnl_visit(25, 1);
        let slot = jrnl_shm_slot(loc);
        if slot.is_null() {
            return;
        }
        let mut seq;
        loop {
            seq = (*slot).seq.load(Ordering::Relaxed);
            if (seq & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            if (*slot).seq.compare_exchange(seq, seq + 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                break;
            }
        }
        fence(Ordering::Release);
        ptr::write_volatile(&raw mut (*slot).lineage, 0);
        fence(Ordering::Release);
        (*slot).seq.store(seq + 2, Ordering::Release);
    }
}
unsafe fn collect_depend_edges(
    objid: u32,
    dependents: bool,
    consumer_heap: u32,
) -> Result<(*mut CDependEdge, usize), sift_host::SiftError> {
    let (mut edges, mut count) = (ptr::null_mut(), 0);
    unsafe {
        sift_pg_base::host_result!(sift_jrnl_edges(objid, dependents, consumer_heap, &mut edges, &mut count,))?;
    }
    Ok((edges, count))
}
pub(crate) fn has_consumer(origin: u32, heap_oid: u32) -> Result<bool, sift_host::SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe { sift_jrnl_has_consumer(origin, heap_oid, output, eb) })
}
fn collect_index_oids(heap: &HostRel) -> Result<(*mut u32, usize), sift_host::SiftError> {
    let (mut oids, mut count) = (ptr::null_mut(), 0);
    unsafe {
        sift_pg_base::host_result!(sift_jrnl_index_oids(heap.as_ptr(), &mut oids, &mut count))?;
    }
    Ok((oids, count))
}
pub unsafe fn sift_f2s3_jrnl_sole_unique_cands_try(
    heap: &HostRel,
) -> Result<(*mut i16, *mut u32, c_int), sift_host::SiftError> {
    unsafe {
        let (raw_oids, nmax) = collect_index_oids(heap)?;
        let mut atts: *mut i16 = ptr::null_mut();
        let mut coids: *mut u32 = ptr::null_mut();
        if nmax > 0 {
            atts = match pg_alloc_cur(nmax * size_of::<i16>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(raw_oids);
                    return Err(e);
                }
            };
            coids = match pg_alloc_cur(nmax * size_of::<u32>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(atts);
                    pg_free(raw_oids);
                    return Err(e);
                }
            };
        }
        let mut nc = 0usize;
        for i in 0..nmax {
            let ioid = *raw_oids.add(i);
            let mut att = 0;
            if let Err(e) = sift_pg_base::host_result!(sift_jrnl_unique_att(heap.as_ptr(), ioid, &mut att)) {
                if !raw_oids.is_null() {
                    pg_free(raw_oids);
                }
                return Err(e);
            }
            if att != 0 {
                *atts.add(nc) = att;
                *coids.add(nc) = ioid;
                nc += 1;
            }
        }
        if !raw_oids.is_null() {
            pg_free(raw_oids);
        }
        Ok((atts, coids, nc as i32))
    }
}
pub unsafe fn sift_f2s3_jrnl_consumer_key_try(
    journal_oid: u32,
    heap: &HostRel,
    att_out: &mut i16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *att_out = 0;
        let heap_oid = sift_pg_base::sys::pg_relation_id(heap.as_ptr().cast());
        let (edges, ne) = collect_depend_edges(journal_oid, true, heap_oid)?;
        let (mut found, mut conflict) = (0i16, false);
        for i in 0..ne {
            let e = *edges.add(i);
            let (cedges, nce) = match collect_depend_edges(e.rel, false, 0) {
                Ok(v) => v,
                Err(e) => {
                    if !edges.is_null() {
                        pg_free(edges);
                    }
                    return Err(e);
                }
            };
            for j in 0..nce {
                let ce = *cedges.add(j);
                if ce.deptype != DEPENDENCY_NORMAL || ce.other_subid != 0 || ce.rel_subid != 0 || ce.rel == journal_oid
                {
                    continue;
                }
                let mut att = 0;
                if let Err(err) = sift_pg_base::host_result!(sift_jrnl_consumer_att(ce.rel, heap_oid, &mut att)) {
                    if !cedges.is_null() {
                        pg_free(cedges);
                    }
                    if !edges.is_null() {
                        pg_free(edges);
                    }
                    return Err(err);
                }
                if att == 0 {
                    continue;
                }
                if found == 0 {
                    found = att;
                } else if found != att {
                    found = 0;
                    conflict = true;
                    break;
                }
            }
            if !cedges.is_null() {
                pg_free(cedges);
            }
            if conflict {
                break;
            }
        }
        if !edges.is_null() {
            pg_free(edges);
        }
        *att_out = found;
        Ok(())
    }
}
pub unsafe fn sift_f2s3_jrnl_check_drop_nn_try(heap_oid: u32, att: i16, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut heap = ptr::null_mut();
            sift_pg_base::host_result!(sift_jrnl_heap_open(heap_oid, &mut heap))?;
            let res: Result<(), sift_host::SiftError> = (|| {
                let (oids, noids) = collect_index_oids(&*heap.cast::<sift_abi::HostRel>())?;
                for i in 0..noids {
                    let ioid = *oids.add(i);
                    let mut key = 0;
                    if let Err(e) = sift_pg_base::host_result!(sift_jrnl_key_att(ioid, &mut key)) {
                        pg_free(oids);
                        return Err(e);
                    }
                    if key != att {
                        continue;
                    }
                    let (edges, ne) = match collect_depend_edges(ioid, true, 0) {
                        Ok(v) => v,
                        Err(e) => {
                            pg_free(oids);
                            return Err(e);
                        }
                    };
                    for j in 0..ne {
                        let e = *edges.add(j);
                        if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
                            continue;
                        }
                        if let Err(err) =
                            sift_pg_base::host_result!(sift_jrnl_check_dependency(heap.cast(), e.rel, att))
                        {
                            pg_free(edges);
                            pg_free(oids);
                            return Err(err);
                        }
                    }
                    if !edges.is_null() {
                        pg_free(edges);
                    }
                }
                if !oids.is_null() {
                    pg_free(oids);
                }
                Ok(())
            })();
            sift_pg_base::pg::externs::table_close(heap.cast(), sift_pg_base::abi::consts::NO_LOCK);
            res
        })
    }
}

pub unsafe fn sift_f2s3_jrnl_discover_specs_try(
    heap: &HostRel,
    index_oid: u32,
) -> Result<MapSpecSet, sift_host::SiftError> {
    unsafe {
        let mut set = MapSpecSet { specs: [JournalMapSpec::default(); MAP_SPECS_MAX], n: 0, overflow: false };
        let (edges, ne) = collect_depend_edges(index_oid, true, 0)?;
        let mut n = 0;
        for i in 0..ne {
            let e = *edges.add(i);
            if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
                continue;
            }
            let (mut lk, mut k0, mut k1, mut valid) = (0, 0, 0, false);
            if let Err(err) = sift_pg_base::host_result!(sift_jrnl_lookup_spec(
                heap.as_ptr(),
                e.rel,
                &mut lk,
                &mut k0,
                &mut k1,
                &mut valid,
                &mut set.overflow
            )) {
                if !edges.is_null() {
                    pg_free(edges);
                }
                return Err(err);
            }
            if valid {
                if n < 64 {
                    sift_f2s3_jrnl_visit(15, 1);
                    set.add(lk, k0, k1, (crate::host::bindings().preagg.sift_lookup_spec_sig)(lk, k0, k1));
                    n += 1;
                } else {
                    set.overflow = true;
                }
            }
        }
        sift_pg_base::guard::free_opt(edges);
        Ok(set)
    }
}

#[derive(Clone, Copy)]
pub(super) enum JournalRow<'a> {
    Heap(&'a HeapTupleData),
    Index(&'a HostRel, &'a [MaybeUninit<u64>], &'a [bool]),
}

pub(super) unsafe fn sift_f2s3_jrnl_tuple_map_hash_try(
    heap: &HostRel,
    row: JournalRow<'_>,
    spec: &JournalMapSpec,
) -> Result<(Option<i64>, bool), sift_host::SiftError> {
    unsafe {
        let (index, tup, values, isnull) = match row {
            JournalRow::Heap(tup) => (ptr::null_mut(), ptr::from_ref(tup).cast_mut(), ptr::null(), ptr::null()),
            JournalRow::Index(index, values, nulls) => {
                (index.as_ptr(), ptr::null_mut(), values.as_ptr().cast(), nulls.as_ptr())
            }
        };
        let atts = [spec.lk_attr, spec.key[0], spec.key[1]];
        let mut ptrs = [ptr::null::<c_char>(); 3];
        let mut lens = [0u32; 3];
        let mut detoast = [ptr::null_mut(); 3];
        let mut ok = true;
        let mut covered = true;
        for i in 0..3 {
            if atts[i] == 0 {
                continue;
            }
            if let Err(err) = sift_pg_base::host_result!(sift_jrnl_tuple_text(
                heap.as_ptr(),
                index,
                tup,
                values,
                isnull,
                atts[i],
                &mut ptrs[i],
                &mut lens[i],
                &mut detoast[i],
                &mut covered,
            )) {
                for p in detoast {
                    if !p.is_null() {
                        pg_free(p);
                    }
                }
                return Err(err);
            }
            if ptrs[i].is_null() {
                ok = false;
                break;
            }
        }
        let hash = if ok {
            sift_f2s3_jrnl_test_add(2, 1);
            Some((crate::host::bindings().preagg.sift_map_key_hash)(
                spec.sig, ptrs[0], lens[0], ptrs[1], lens[1], ptrs[2], lens[2],
            ) as i64)
        } else {
            None
        };
        for p in detoast {
            if !p.is_null() {
                pg_free(p);
            }
        }
        Ok((hash, covered))
    }
}

pub(super) unsafe fn sift_f2s3_jrnl_heap_fetch_map_try(
    heap: &HostRel,
    heap_tid: &sift_abi::ffi::CItemPointerData,
    specs: &[JournalMapSpec],
    hashes: &mut [Option<i64>],
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sift_f2s3_jrnl_test_add(1, 1);
        let mut tup_buf = HeapTupleData {
            t_len: 0,
            t_self: sift_pg_sys::pg::ItemPointerData {
                ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: 0, bi_lo: 0 },
                ip_posid: 0,
            },
            t_tableOid: 0,
            t_data: ptr::null_mut(),
        };
        let mut buf = 0;
        let mut fetch_ok = false;
        sift_pg_base::host_result!(sift_jrnl_fetch(
            heap.as_ptr(),
            ptr::from_ref(heap_tid).cast(),
            &mut tup_buf,
            &mut buf,
            &mut fetch_ok,
        ))?;
        let out_res = if fetch_ok {
            let row = JournalRow::Heap(&tup_buf);
            specs
                .iter()
                .zip(hashes)
                .try_for_each(|(spec, hash)| {
                    *hash = sift_f2s3_jrnl_tuple_map_hash_try(heap, row, spec)?.0;
                    Ok(())
                })
                .map(|()| true)
        } else {
            Ok(false)
        };
        if buf != 0 {
            sift_jrnl_release(buf);
        }
        out_res
    }
}
sift_pg_base::pg_extern! {
    fn sift_jrnl_shm(bytes: usize, out: *mut *mut c_void) -> bool;
    pub fn sift_f2s3_jrnl_added_extract(heap: *mut HostRel, index: *mut HostRel, values: *const c_void, isnull: *const bool, heap_tid: *const c_void, key_att: i16, has_key: *mut bool, key_out: *mut i64, tid_out: *mut u64);
    #[link_name = "ReleaseBuffer"]
    fn sift_jrnl_release(buf: c_int);
}
sift_pg_base::pg_status! {
    fn sift_jrnl_edges(objid: u32, dependents: bool, consumer_heap: u32, out: *mut *mut CDependEdge, count: *mut usize);
    pub(crate) fn sift_jrnl_index_oids(heap: *mut HostRel, out: *mut *mut u32, count: *mut usize);
    fn sift_jrnl_has_consumer(origin: u32, heap_oid: u32, found: *mut bool);
    fn sift_jrnl_unique_att(heap: *mut HostRel, index: u32, att: *mut i16);
    fn sift_jrnl_consumer_att(index: u32, heap: u32, att: *mut i16);
    fn sift_jrnl_heap_open(oid: u32, out: *mut *mut sift_abi::HostRel);
    fn sift_jrnl_key_att(index: u32, att: *mut i16);
    fn sift_jrnl_check_dependency(heap: *mut HostRel, oid: u32, att: i16);
    fn sift_jrnl_lookup_spec(heap: *mut HostRel, oid: u32, lk: *mut i16, k0: *mut i16, k1: *mut i16, valid: *mut bool, overflow: *mut bool);
    fn sift_jrnl_tuple_text(heap: *mut HostRel, index: *mut HostRel, tup: *mut sift_pg_sys::pg::HeapTupleData, values: *const c_void, isnull: *const bool, att: i16, data: *mut *const c_char, len: *mut u32, owned: *mut *mut c_void, covered: *mut bool);
    pub fn sift_f2s3_jrnl_ended_keys_try(heap: *mut HostRel, old: *mut sift_pg_sys::pg::HeapTupleData, repl: *mut sift_pg_sys::pg::HeapTupleData, att: i16, attrs: u64, old_null: *mut bool, old_ok: *mut bool, old_k: *mut i64, new_null: *mut bool, new_ok: *mut bool, new_k: *mut i64, tid_out: *mut u64);
    fn sift_jrnl_fetch(heap: *mut HostRel, tid: *const c_void, tup: *mut sift_pg_sys::pg::HeapTupleData, buf: *mut c_int, found: *mut bool);
}
