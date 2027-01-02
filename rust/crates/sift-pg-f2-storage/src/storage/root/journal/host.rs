use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::root::journal::prims::{jrnl_visit, sift_f2s3_jrnl_test_add};
use crate::guard::run_ffi;
use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::dirty::{JournalMapSpec, MAP_SPECS_MAX, MapSpecSet};
use sift_f2_wire::key_journal::read::Cache as JrnlShmCache;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_sys::pg::HeapTupleData;
const SIFT_KJ_SHM_SLOTS: usize = 256;
use crate::abi::consts::PG_CACHE_LINE_SIZE;
use sift_pg_base::abi::consts::DEPENDENCY_NORMAL;
#[repr(C, align(128))]
#[derive(Debug)]
struct SiftJrnlShmSlot {
    seq: AtomicU64,
    locator: [AtomicU32; 3],
    lineage: AtomicU64,
    max_xid: AtomicU32,
    max_trim: AtomicU32,
    attrs: AtomicU64,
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
    jrnl_visit(24, 1);
    let t = ptr.map_addr(|addr| addr.next_multiple_of(PG_CACHE_LINE_SIZE));
    unsafe { sift_pg_base::guard::opt_slice_mut(t.cast::<u8>(), size_of::<SiftJrnlShmTable>()).fill(0) };
}
fn jrnl_shm_slot(loc: &CRelFileLocator) -> Option<&'static SiftJrnlShmSlot> {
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
        // SAFETY: the segment stays mapped until the backend ends, and all of it is atomics.
        tbl.as_ref().map(|tbl| &tbl.slots[hash_locator(loc)])
    }
}
fn locator_words(loc: &CRelFileLocator) -> [u32; 3] {
    [loc.spc_oid, loc.db_oid, loc.rel_number]
}
fn rel_locator(index: &HostRel) -> (CRelFileLocator, bool) {
    let in_rec = unsafe { crate::pg::externs::sift_r3_host_recovery_in_progress() };
    (sift_pg_base::pg::RelFields::locator(index), in_rec)
}
#[derive(Debug)]
pub(crate) struct JrnlShmPublish {
    slot: &'static SiftJrnlShmSlot,
    loc: CRelFileLocator,
    lineage: u64,
    seq0: u64,
}
impl JrnlShmPublish {
    pub fn publish(self, val: &JrnlShmCache) {
        if self.slot.seq.compare_exchange(self.seq0, self.seq0 + 1, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            return;
        }
        fence(Ordering::Release);
        for (word, value) in self.slot.locator.iter().zip(locator_words(&self.loc)) {
            word.store(value, Ordering::Relaxed);
        }
        self.slot.lineage.store(self.lineage, Ordering::Relaxed);
        self.slot.max_xid.store(val.max_xid, Ordering::Relaxed);
        self.slot.max_trim.store(val.max_trim, Ordering::Relaxed);
        self.slot.attrs.store(val.attrs, Ordering::Relaxed);
        fence(Ordering::Release);
        self.slot.seq.store(self.seq0 + 2, Ordering::Release);
    }
}
#[derive(Debug)]
pub(crate) struct JrnlShmView;
impl JrnlShmView {
    pub fn lookup(index: &HostRel, lineage: u64) -> (Option<JrnlShmCache>, Option<JrnlShmPublish>) {
        let (loc_rel, in_rec) = rel_locator(index);
        if in_rec {
            return (None, None);
        }
        let Some(slot) = jrnl_shm_slot(&loc_rel) else {
            return (None, None);
        };
        let s1 = slot.seq.load(Ordering::Relaxed);
        if (s1 & 1) != 0 {
            return (None, None);
        }
        fence(Ordering::Acquire);
        let loc = slot.locator.each_ref().map(|word| word.load(Ordering::Relaxed));
        let lin = slot.lineage.load(Ordering::Relaxed);
        let val = JrnlShmCache {
            max_xid: slot.max_xid.load(Ordering::Relaxed),
            max_trim: slot.max_trim.load(Ordering::Relaxed),
            attrs: slot.attrs.load(Ordering::Relaxed),
        };
        fence(Ordering::Acquire);
        let s2 = slot.seq.load(Ordering::Relaxed);
        if s1 != s2 {
            return (None, None);
        }
        let pub_token = JrnlShmPublish { slot, loc: loc_rel, lineage, seq0: s1 };
        let hit = (lin == lineage && loc == locator_words(&loc_rel)).then_some(val);
        (hit, Some(pub_token))
    }
    pub fn invalidate(loc: &CRelFileLocator) {
        jrnl_visit(25, 1);
        let Some(slot) = jrnl_shm_slot(loc) else {
            return;
        };
        let mut seq;
        loop {
            seq = slot.seq.load(Ordering::Relaxed);
            if (seq & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            if slot.seq.compare_exchange(seq, seq + 1, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                break;
            }
        }
        fence(Ordering::Release);
        slot.lineage.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        slot.seq.store(seq + 2, Ordering::Release);
    }
}
fn collect_depend_edges(
    objid: u32,
    dependents: bool,
    consumer_heap: u32,
) -> Result<Vec<CDependEdge>, sift_host::SiftError> {
    let (mut edges, mut count) = (ptr::null_mut(), 0);
    unsafe {
        sift_pg_base::host_result!(sift_jrnl_edges(objid, dependents, consumer_heap, &mut edges, &mut count))?;
        let list = opt_slice(edges, count).to_vec();
        sift_pg_base::guard::free_opt(edges);
        Ok(list)
    }
}
pub(crate) fn has_consumer(origin: u32, heap_oid: u32) -> Result<bool, sift_host::SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe { sift_jrnl_has_consumer(origin, heap_oid, output, eb) })
}
pub(crate) fn collect_index_oids(heap: &HostRel) -> Result<Vec<u32>, sift_host::SiftError> {
    let (mut oids, mut count) = (ptr::null_mut(), 0);
    unsafe {
        sift_pg_base::host_result!(sift_jrnl_index_oids(heap.as_ptr(), &mut oids, &mut count))?;
        let list = opt_slice(oids, count).to_vec();
        sift_pg_base::guard::free_opt(oids);
        Ok(list)
    }
}
pub fn sift_f2s3_jrnl_sole_unique_cands_try(heap: &HostRel) -> Result<Vec<(i16, u32)>, sift_host::SiftError> {
    let mut cands = Vec::new();
    for ioid in collect_index_oids(heap)? {
        let mut att = 0;
        unsafe { sift_pg_base::host_result!(sift_jrnl_unique_att(heap.as_ptr(), ioid, &mut att))? };
        if att != 0 {
            cands.push((att, ioid));
        }
    }
    Ok(cands)
}
pub fn sift_f2s3_jrnl_consumer_key_try(
    journal_oid: u32,
    heap: &HostRel,
    att_out: &mut i16,
) -> Result<(), sift_host::SiftError> {
    *att_out = 0;
    let heap_oid = unsafe { sift_pg_base::sys::pg_relation_id(heap.as_ptr().cast()) };
    let (mut found, mut conflict) = (0i16, false);
    for e in collect_depend_edges(journal_oid, true, heap_oid)? {
        for ce in collect_depend_edges(e.rel, false, 0)? {
            if ce.deptype != DEPENDENCY_NORMAL || ce.other_subid != 0 || ce.rel_subid != 0 || ce.rel == journal_oid {
                continue;
            }
            let mut att = 0;
            unsafe { sift_pg_base::host_result!(sift_jrnl_consumer_att(ce.rel, heap_oid, &mut att)) }?;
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
        if conflict {
            break;
        }
    }
    *att_out = found;
    Ok(())
}
pub fn sift_f2s3_jrnl_check_drop_nn_try(heap_oid: u32, att: i16, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut heap = ptr::null_mut();
            sift_pg_base::host_result!(sift_jrnl_heap_open(heap_oid, &mut heap))?;
            let res: Result<(), sift_host::SiftError> = (|| {
                for ioid in collect_index_oids(&*heap.cast::<sift_abi::HostRel>())? {
                    let mut key = 0;
                    sift_pg_base::host_result!(sift_jrnl_key_att(ioid, &mut key))?;
                    if key != att {
                        continue;
                    }
                    for e in collect_depend_edges(ioid, true, 0)? {
                        if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
                            continue;
                        }
                        sift_pg_base::host_result!(sift_jrnl_check_dependency(heap.cast(), e.rel, att))?;
                    }
                }
                Ok(())
            })();
            sift_pg_base::pg::externs::table_close(heap.cast(), sift_pg_base::abi::consts::NO_LOCK);
            res
        })
    }
}

pub fn sift_f2s3_jrnl_discover_specs_try(
    heap: &HostRel,
    index_oid: u32,
) -> Result<MapSpecSet, sift_host::SiftError> {
    let mut set = MapSpecSet { specs: [JournalMapSpec::default(); MAP_SPECS_MAX], n: 0, overflow: false };
    let mut n = 0;
    for e in collect_depend_edges(index_oid, true, 0)? {
        if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
            continue;
        }
        let (mut lk, mut k0, mut k1, mut valid) = (0, 0, 0, false);
        unsafe {
            sift_pg_base::host_result!(sift_jrnl_lookup_spec(
                heap.as_ptr(),
                e.rel,
                &mut lk,
                &mut k0,
                &mut k1,
                &mut valid,
                &mut set.overflow
            ))
        }?;
        if valid {
            if n < 64 {
                jrnl_visit(15, 1);
                let sig = (crate::host::bindings().preagg.sift_lookup_spec_sig)(lk, k0, k1);
                set.add(lk, k0, k1, sig);
                n += 1;
            } else {
                set.overflow = true;
            }
        }
    }
    Ok(set)
}

#[derive(Clone, Copy)]
enum JournalRowInner<'a> {
    Heap(&'a HeapTupleData),
    Index(&'a HostRel, &'a [MaybeUninit<u64>], &'a [bool]),
}
#[derive(Clone, Copy)]
pub(super) struct JournalRow<'a>(JournalRowInner<'a>);
impl<'a> JournalRow<'a> {
    pub(super) fn heap(tup: &'a HeapTupleData) -> Self {
        Self(JournalRowInner::Heap(tup))
    }
    pub(super) fn index(
        index: &'a HostRel,
        values: &'a [MaybeUninit<u64>],
        nulls: &'a [bool],
    ) -> Result<Self, sift_host::SiftError> {
        let ncols = index.column_count();
        if values.len() < ncols || nulls.len() < ncols {
            return Err(sift_host::SiftError::invariant("journal index row slice shorter than column count"));
        }
        Ok(Self(JournalRowInner::Index(index, values, nulls)))
    }
}
pub(super) struct EndedKeys {
    pub old_null: bool,
    pub old_ok: bool,
    pub old_k: i64,
    pub new_null: bool,
    pub new_ok: bool,
    pub new_k: i64,
    pub tid: u64,
}
pub(super) fn jrnl_ended_keys(
    heap: &HostRel,
    old: &HeapTupleData,
    replacement: Option<&HeapTupleData>,
    att: i16,
    attrs: u64,
) -> Result<EndedKeys, sift_host::SiftError> {
    let (mut old_head, mut new_head) = (*old, replacement.copied());
    let old_arg = &raw mut old_head;
    let new_arg = new_head.as_mut().map_or(ptr::null_mut(), ptr::from_mut);
    let mut out = EndedKeys {
        old_null: false,
        old_ok: false,
        old_k: 1,
        new_null: false,
        new_ok: false,
        new_k: 0,
        tid: 0,
    };
    unsafe {
        sift_pg_base::host_result!(sift_f2s3_jrnl_ended_keys_try(
            heap.as_ptr(),
            old_arg,
            new_arg,
            att,
            attrs,
            &mut out.old_null,
            &mut out.old_ok,
            &mut out.old_k,
            &mut out.new_null,
            &mut out.new_ok,
            &mut out.new_k,
            &mut out.tid,
        ))
    }?;
    Ok(out)
}
pub(super) fn jrnl_added_extract(
    heap: &HostRel,
    row: JournalRow<'_>,
    heap_tid: &sift_abi::ffi::CItemPointerData,
    key_att: i16,
) -> (bool, i64, u64) {
    let JournalRowInner::Index(index, values, nulls) = row.0 else {
        return (false, 0, 0);
    };
    let (mut has_key, mut k, mut tid) = (false, 0i64, 0u64);
    unsafe {
        sift_f2s3_jrnl_added_extract(
            heap.as_ptr(),
            index.as_ptr(),
            values.as_ptr().cast(),
            nulls.as_ptr(),
            ptr::from_ref(heap_tid).cast(),
            key_att,
            &mut has_key,
            &mut k,
            &mut tid,
        );
    }
    (has_key, k, tid)
}

pub(super) fn sift_f2s3_jrnl_tuple_map_hash_try(
    heap: &HostRel,
    row: JournalRow<'_>,
    spec: &JournalMapSpec,
) -> Result<(Option<i64>, bool), sift_host::SiftError> {
    unsafe {
        let (index, tup, values, isnull) = match row.0 {
            JournalRowInner::Heap(tup) => (ptr::null_mut(), ptr::from_ref(tup).cast_mut(), ptr::null(), ptr::null()),
            JournalRowInner::Index(index, values, nulls) => {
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

pub(super) fn sift_f2s3_jrnl_heap_fetch_map_try(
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
            let row = JournalRow::heap(&tup_buf);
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
