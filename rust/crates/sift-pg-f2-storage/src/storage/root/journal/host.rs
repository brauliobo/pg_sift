use crate::f2::storage::abi::base::{CRelFileLocator, pg_free};
use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::root::journal::prims::{sift_f2s3_jrnl_test_add, sift_f2s3_jrnl_visit};
use crate::guard::run_ffi;
use crate::host::{sift_lookup_spec_sig, sift_map_key_hash};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering, fence};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::dirty::JournalMapSpec;
use sift_f2_wire::key_journal::read::Cache as JrnlShmCache;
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
#[inline]
fn align_up_64(p: *mut c_void) -> *mut SiftJrnlShmTable {
    let a = p as usize;
    let aligned = (a + (PG_CACHE_LINE_SIZE - 1)) & !(PG_CACHE_LINE_SIZE - 1);
    aligned as *mut SiftJrnlShmTable
}
#[inline]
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
        let t = align_up_64(ptr);
        ptr::write_bytes(t.cast::<u8>(), 0, size_of::<SiftJrnlShmTable>());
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
                    JRNL_SHM.store(align_up_64(raw), Ordering::Release);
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
unsafe fn rel_locator(index: *mut HostRel, in_rec_out: &mut bool) -> CRelFileLocator {
    unsafe {
        *in_rec_out = crate::pg::externs::sift_r3_host_recovery_in_progress();

        {
            let loc = crate::f2::manifest::pg_io::sift_f2_pg_rel_locator(index);
            core::ptr::read(loc)
        }
    }
}
pub unsafe fn sift_f2s3_jrnl_shm_lookup(
    index: *mut HostRel,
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
pub unsafe fn sift_f2s3_jrnl_shm_publish(
    index: *mut HostRel,
    lineage: u64,
    seq0: u64,
    val: &JrnlShmCache,
) {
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
        if (*slot)
            .seq
            .compare_exchange(seq0, seq0 + 1, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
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
pub(crate) unsafe fn sift_f2s3_jrnl_shm_inval_rs(loc: *const CRelFileLocator) {
    unsafe {
        sift_f2s3_jrnl_visit(25, 1);
        let slot = jrnl_shm_slot(&*loc);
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
            if (*slot)
                .seq
                .compare_exchange(seq, seq + 1, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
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
    err: &mut SiftErrBuf,
) -> Result<(*mut CDependEdge, usize), SiftStatus> {
    let (mut edges, mut count) = (ptr::null_mut(), 0);
    let st = unsafe {
        sift_jrnl_edges(
            objid,
            dependents,
            consumer_heap,
            &mut edges,
            &mut count,
            err,
        )
    };
    st.into_result()?;
    Ok((edges, count))
}
pub(crate) fn has_consumer(origin: u32, heap_oid: u32) -> Result<bool, sift_host::SiftError> {
    sift_pg_base::guard::host_out(false, |output, eb| unsafe {
        sift_jrnl_has_consumer(origin, heap_oid, output, eb)
    })
}
unsafe fn collect_index_oids(
    heap: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let (mut oids, mut count) = (ptr::null_mut(), 0);
    let st = unsafe { sift_jrnl_index_oids(heap, &mut oids, &mut count, err) };
    st.into_result()?;
    Ok((oids, count))
}
pub unsafe fn sift_f2s3_jrnl_sole_unique_cands_try(
    heap: *mut HostRel,
    atts_out: &mut *mut i16,
    oids_out: &mut *mut u32,
    n_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *atts_out = ptr::null_mut();
        *oids_out = ptr::null_mut();
        *n_out = 0;
        let (raw_oids, nmax) = sift_pg_base::try_status!(value, collect_index_oids(heap, err));
        let mut atts: *mut i16 = ptr::null_mut();
        let mut coids: *mut u32 = ptr::null_mut();
        if nmax > 0 {
            atts = match pg_alloc_cur(nmax * size_of::<i16>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(raw_oids);
                    return run_ffi(err, || Err(e));
                }
            };
            coids = match pg_alloc_cur(nmax * size_of::<u32>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(atts);
                    pg_free(raw_oids);
                    return run_ffi(err, || Err(e));
                }
            };
        }
        let mut nc = 0usize;
        for i in 0..nmax {
            let ioid = *raw_oids.add(i);
            let mut att = 0;
            let st = sift_jrnl_unique_att(heap, ioid, &mut att, err);
            if st != SiftStatus::Ok {
                if !raw_oids.is_null() {
                    pg_free(raw_oids);
                }
                return st;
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
        *atts_out = atts;
        *oids_out = coids;
        *n_out = nc as i32;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2s3_jrnl_consumer_key_try(
    journal_oid: u32,
    heap: *mut HostRel,
    att_out: &mut i16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *att_out = 0;
        let heap_oid = sift_pg_col::pg_prim::sift_cpg_rel_oid(heap);
        let (edges, ne) = sift_pg_base::try_status!(
            value,
            collect_depend_edges(journal_oid, true, heap_oid, err)
        );
        let (mut found, mut conflict) = (0i16, false);
        for i in 0..ne {
            let e = *edges.add(i);
            let (cedges, nce) = match collect_depend_edges(e.rel, false, 0, err) {
                Ok(v) => v,
                Err(st) => {
                    if !edges.is_null() {
                        pg_free(edges);
                    }
                    return st;
                }
            };
            for j in 0..nce {
                let ce = *cedges.add(j);
                if ce.deptype != DEPENDENCY_NORMAL
                    || ce.other_subid != 0
                    || ce.rel_subid != 0
                    || ce.rel == journal_oid
                {
                    continue;
                }
                let mut att = 0;
                let st = sift_jrnl_consumer_att(ce.rel, heap_oid, &mut att, err);
                if st != SiftStatus::Ok {
                    if !cedges.is_null() {
                        pg_free(cedges);
                    }
                    if !edges.is_null() {
                        pg_free(edges);
                    }
                    return st;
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
        SiftStatus::Ok
    }
}
pub unsafe fn sift_f2s3_jrnl_check_drop_nn_try(
    heap_oid: u32,
    att: i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut heap = ptr::null_mut();
        sift_pg_base::try_status!(sift_jrnl_heap_open(heap_oid, &mut heap, err));
        let res = (|| -> Result<(), SiftStatus> {
            let (oids, noids) = collect_index_oids(heap.cast(), &mut *err)?;
            for i in 0..noids {
                let ioid = *oids.add(i);
                let mut key = 0;
                let st = sift_jrnl_key_att(ioid, &mut key, err);
                if st != SiftStatus::Ok {
                    pg_free(oids);
                    return Err(st);
                }
                if key != att {
                    continue;
                }
                let (edges, ne) = match collect_depend_edges(ioid, true, 0, &mut *err) {
                    Ok(v) => v,
                    Err(st) => {
                        pg_free(oids);
                        return Err(st);
                    }
                };
                for j in 0..ne {
                    let e = *edges.add(j);
                    if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
                        continue;
                    }
                    let st = sift_jrnl_check_dependency(heap.cast(), e.rel, att, err);
                    if st != SiftStatus::Ok {
                        pg_free(edges);
                        pg_free(oids);
                        return Err(st);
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
        sift_jrnl_heap_close(heap.cast());
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
#[derive(Debug)]
pub struct SiftF2s3JrnlDiscoverSpecsTryArgs<'a0, 'a1, 'a2> {
    pub heap: *mut HostRel,
    pub index_oid: u32,
    pub lk_out: *mut i16,
    pub k0_out: *mut i16,
    pub k1_out: *mut i16,
    pub sig_out: *mut u32,
    pub max_out: c_int,
    pub n_out: &'a0 mut c_int,
    pub ovf_out: &'a1 mut bool,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn sift_f2s3_jrnl_discover_specs_try(
    SiftF2s3JrnlDiscoverSpecsTryArgs {
        heap,
        index_oid,
        lk_out,
        k0_out,
        k1_out,
        sig_out,
        max_out,
        n_out,
        ovf_out,
        err,
    }: SiftF2s3JrnlDiscoverSpecsTryArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *n_out = 0;
        *ovf_out = false;
        let (edges, ne) =
            sift_pg_base::try_status!(value, collect_depend_edges(index_oid, true, 0, err));
        let mut n: c_int = 0;
        for i in 0..ne {
            let e = *edges.add(i);
            if e.deptype != DEPENDENCY_NORMAL || e.other_subid != 0 || e.rel_subid != 0 {
                continue;
            }
            let (mut lk, mut k0, mut k1, mut valid) = (0, 0, 0, false);
            let st = sift_jrnl_lookup_spec(
                heap, e.rel, &mut lk, &mut k0, &mut k1, &mut valid, ovf_out, err,
            );
            if st != SiftStatus::Ok {
                if !edges.is_null() {
                    pg_free(edges);
                }
                return st;
            }
            if valid {
                if n < max_out {
                    *lk_out.add(n as usize) = lk;
                    *k0_out.add(n as usize) = k0;
                    *k1_out.add(n as usize) = k1;
                    *sig_out.add(n as usize) = sift_lookup_spec_sig(lk, k0, k1);
                    n += 1;
                } else {
                    *ovf_out = true;
                }
            }
        }
        if !edges.is_null() {
            pg_free(edges);
        }
        *n_out = n;
        SiftStatus::Ok
    }
}
struct TupleMapHashOneArgs<'a0, 'a1, 'a2> {
    heap: *mut HostRel,
    index: *mut HostRel,
    tup: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    spec: &'a0 JournalMapSpec,
    covered_out: *mut bool,
    hash_out: &'a1 mut i64,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn tuple_map_hash_one(
    TupleMapHashOneArgs {
        heap,
        index,
        tup,
        values,
        isnull,
        spec,
        covered_out,
        hash_out,
        err,
    }: TupleMapHashOneArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let atts = [spec.lk_attr, spec.key[0], spec.key[1]];
        let mut ptrs = [ptr::null::<c_char>(); 3];
        let mut lens = [0u32; 3];
        let mut detoast = [ptr::null_mut::<c_void>(); 3];
        let mut ok = true;
        sift_pg_base::guard::write_opt(covered_out, true);
        for i in 0..3 {
            if atts[i] == 0 {
                continue;
            }
            let st = sift_jrnl_tuple_text(
                heap,
                index,
                tup,
                values,
                isnull,
                atts[i],
                &mut ptrs[i],
                &mut lens[i],
                &mut detoast[i],
                covered_out,
                err,
            );
            if st != SiftStatus::Ok {
                for p in detoast {
                    if !p.is_null() {
                        pg_free(p);
                    }
                }
                return Err(st);
            }
            if ptrs[i].is_null() {
                ok = false;
                break;
            }
        }
        if ok {
            sift_f2s3_jrnl_test_add(2, 1);
            *hash_out = sift_map_key_hash(
                spec.sig, ptrs[0], lens[0], ptrs[1], lens[1], ptrs[2], lens[2],
            ) as i64;
        }
        for p in detoast {
            if !p.is_null() {
                pg_free(p);
            }
        }
        Ok(ok)
    }
}
#[derive(Debug)]
pub struct SiftF2s3JrnlTupleMapHashTryArgs<'a0, 'a1, 'a2, 'a3> {
    pub heap: *mut HostRel,
    pub index: *mut HostRel,
    pub tup: *mut c_void,
    pub values: *const c_void,
    pub isnull: *const bool,
    pub spec: &'a0 JournalMapSpec,
    pub covered_out: *mut bool,
    pub hash_out: &'a1 mut i64,
    pub ok_out: &'a2 mut bool,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn sift_f2s3_jrnl_tuple_map_hash_try(
    SiftF2s3JrnlTupleMapHashTryArgs {
        heap,
        index,
        tup,
        values,
        isnull,
        spec,
        covered_out,
        hash_out,
        ok_out,
        err,
    }: SiftF2s3JrnlTupleMapHashTryArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        match tuple_map_hash_one(TupleMapHashOneArgs {
            heap,
            index,
            tup,
            values,
            isnull,
            spec,
            covered_out,
            hash_out: &mut *(hash_out),
            err,
        }) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
#[derive(Debug)]
pub struct SiftF2s3JrnlHeapFetchMapTryArgs<'a0, 'a1> {
    pub heap: *mut HostRel,
    pub heap_tid: *const c_void,
    pub specs: *const JournalMapSpec,
    pub nspecs: c_int,
    pub start_i: c_int,
    pub has_map_out: *mut bool,
    pub hashes_out: *mut i64,
    pub fetch_ok_out: &'a0 mut bool,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_f2s3_jrnl_heap_fetch_map_try(
    SiftF2s3JrnlHeapFetchMapTryArgs {
        heap,
        heap_tid,
        specs,
        nspecs,
        start_i,
        has_map_out,
        hashes_out,
        fetch_ok_out,
        err,
    }: SiftF2s3JrnlHeapFetchMapTryArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        *fetch_ok_out = false;
        sift_f2s3_jrnl_test_add(1, 1);
        let mut tup_buf = [0u64; 8];
        let mut buf = 0;
        sift_pg_base::try_status!(sift_jrnl_fetch(
            heap,
            heap_tid,
            tup_buf.as_mut_ptr().cast(),
            &mut buf,
            fetch_ok_out,
            err,
        ));
        let mut out_st = SiftStatus::Ok;
        if *fetch_ok_out {
            for i in start_i..nspecs {
                let mut h = 0i64;
                match tuple_map_hash_one(TupleMapHashOneArgs {
                    heap,
                    index: ptr::null_mut(),
                    tup: tup_buf.as_mut_ptr().cast(),
                    values: ptr::null(),
                    isnull: ptr::null(),
                    spec: &*specs.add(i as usize),
                    covered_out: ptr::null_mut(),
                    hash_out: &mut h,
                    err,
                }) {
                    Ok(ok) => {
                        *has_map_out.add(i as usize) = ok;
                        *hashes_out.add(i as usize) = h;
                    }
                    Err(e) => {
                        out_st = e;
                        break;
                    }
                }
            }
        }
        if buf != 0 {
            sift_jrnl_release(buf);
        }
        out_st
    }
}
unsafe extern "C" {
    fn sift_jrnl_shm(bytes: usize, out: *mut *mut c_void) -> bool;
    fn sift_jrnl_edges(
        objid: u32,
        dependents: bool,
        consumer_heap: u32,
        out: *mut *mut CDependEdge,
        count: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_jrnl_index_oids(
        heap: *mut HostRel,
        out: *mut *mut u32,
        count: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_has_consumer(
        origin: u32,
        heap_oid: u32,
        found: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_unique_att(
        heap: *mut HostRel,
        index: u32,
        att: *mut i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_consumer_att(
        index: u32,
        heap: u32,
        att: *mut i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_heap_open(oid: u32, out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_jrnl_heap_close(heap: *mut HostRel);
    fn sift_jrnl_key_att(index: u32, att: *mut i16, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_jrnl_check_dependency(
        heap: *mut HostRel,
        oid: u32,
        att: i16,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_lookup_spec(
        heap: *mut HostRel,
        oid: u32,
        lk: *mut i16,
        k0: *mut i16,
        k1: *mut i16,
        valid: *mut bool,
        overflow: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_jrnl_tuple_text(
        heap: *mut HostRel,
        index: *mut HostRel,
        tup: *mut c_void,
        values: *const c_void,
        isnull: *const bool,
        att: i16,
        data: *mut *const c_char,
        len: *mut u32,
        owned: *mut *mut c_void,
        covered: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2s3_jrnl_ended_keys_try(
        heap: *mut HostRel,
        old: *mut c_void,
        repl: *mut c_void,
        att: i16,
        attrs: u64,
        old_null: *mut bool,
        old_ok: *mut bool,
        old_k: *mut i64,
        new_null: *mut bool,
        new_ok: *mut bool,
        new_k: *mut i64,
        tid_out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_f2s3_jrnl_added_extract(
        heap: *mut HostRel,
        index: *mut HostRel,
        values: *const c_void,
        isnull: *const bool,
        heap_tid: *const c_void,
        key_att: i16,
        has_key: *mut bool,
        key_out: *mut i64,
        tid_out: *mut u64,
    );
    fn sift_jrnl_fetch(
        heap: *mut HostRel,
        tid: *const c_void,
        tup: *mut c_void,
        buf: *mut c_int,
        found: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "ReleaseBuffer"]
    fn sift_jrnl_release(buf: c_int);
}
