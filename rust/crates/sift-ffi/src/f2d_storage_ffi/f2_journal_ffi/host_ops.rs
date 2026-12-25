//! Rust-owned host orchestration for `f2_journal_ffi`: shared-memory seqlock
//! summary cache, catalog dependency/identity scans, and tuple map hashing.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering, fence};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::key_journal::dirty::JournalMapSpec;
use sift_f2_wire::key_journal::read::Cache as JrnlShmCache;

use crate::f2c_preagg_derived_ffi::lookup_deps::{sift_lookup_spec_sig, sift_map_key_hash};
use crate::f2d_storage_ffi::abi::{CRelFileLocator, pg_free};
use crate::f2d_storage_ffi::f2_journal_ffi::prims::{
    SIFT_JID_NONE, SIFT_JID_NOT_INTEGER, SIFT_JID_OK, journal_attr_bit, sift_f2s3_jrnl_test_add,
    sift_f2s3_jrnl_visit,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::guard::run_ffi;
use crate::r3_f2_pc_ffi::pg_alloc_cur;

const SIFT_KJ_SHM_SLOTS: usize = 256;
const PG_CACHE_LINE_SIZE: usize = 128;
const DEPENDENCY_NORMAL: c_char = b'n' as c_char;
const RELKIND_INDEX: c_char = b'i' as c_char;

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

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDependEdge {
    rel: u32,
    rel_subid: i32,
    subid: i32,
    deptype: c_char,
}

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

#[unsafe(no_mangle)]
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_shm_init_rs(ptr: *mut c_void) {
    // SAFETY: DSM allocator provided `sizeof(SiftJrnlShmTable) + 64` bytes.
    unsafe {
        sift_f2s3_jrnl_visit(24, 1);
        let t = align_up_64(ptr);
        ptr::write_bytes(t.cast::<u8>(), 0, size_of::<SiftJrnlShmTable>());
    }
}

unsafe fn jrnl_shm_slot(loc: &CRelFileLocator) -> *mut SiftJrnlShmSlot {
    if !JRNL_SHM_TRIED.load(Ordering::Acquire) {
        let mut c = F2rCall::new();
        c.u[0] = (size_of::<SiftJrnlShmTable>() + PG_CACHE_LINE_SIZE) as u64;
        // SAFETY: op 42 attaches/creates the DSM segment via `sift_dsm_try`.
        unsafe { c.jt_void(42) };
        if c.b[0] {
            JRNL_SHM_TRIED.store(true, Ordering::Release);
            if !c.p[0].is_null() {
                JRNL_SHM.store(align_up_64(c.p[0]), Ordering::Release);
            }
        }
    }
    let tbl = JRNL_SHM.load(Ordering::Acquire);
    if tbl.is_null() {
        return ptr::null_mut();
    }
    let idx = hash_locator(loc);
    // SAFETY: `idx < SIFT_KJ_SHM_SLOTS`.
    unsafe { (&raw mut (*tbl).slots[idx]).cast() }
}

unsafe fn rel_locator(index: *mut c_void, in_rec_out: *mut bool) -> CRelFileLocator {
    if !in_rec_out.is_null() {
        let mut c = F2rCall::new();
        unsafe { c.jt_void(51) };
        unsafe { *in_rec_out = c.b[0] };
    }
    unsafe {
        let loc = crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_rel_locator(index);
        core::ptr::read(loc.cast::<CRelFileLocator>())
    }
}

pub unsafe fn sift_f2s3_jrnl_shm_lookup(
    index: *mut c_void,
    lineage: u64,
    out: *mut JrnlShmCache,
    seq_out: *mut u64,
    can_publish: *mut bool,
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
    index: *mut c_void,
    lineage: u64,
    seq0: u64,
    val: *const JrnlShmCache,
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
        ptr::write_volatile(&raw mut (*slot).max_xid, (*val).max_xid);
        ptr::write_volatile(&raw mut (*slot).max_trim, (*val).max_trim);
        ptr::write_volatile(&raw mut (*slot).attrs, (*val).attrs);
        fence(Ordering::Release);
        (*slot).seq.store(seq0 + 2, Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_shm_inval_rs(loc: *const CRelFileLocator) {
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
    err: *mut SiftErrBuf,
) -> Result<(*mut CDependEdge, usize), SiftStatus> {
    let mut c = F2rCall::new();
    c.u[0] = u64::from(objid);
    c.b[0] = dependents;
    let st = unsafe { c.jt(63, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((c.p[0].cast(), c.i[0].max(0) as usize))
}

unsafe fn collect_index_oids(
    heap: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<(*mut u32, usize), SiftStatus> {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    let st = unsafe { c.jt(64, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok((c.p[1].cast(), c.i[0].max(0) as usize))
}

pub unsafe fn sift_f2s3_jrnl_ident_ops_try(
    heap: *mut c_void,
    index: *mut c_void,
    op: c_int,
    att: i16,
    oid_out: *mut u32,
    att_out: *mut i16,
    status_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.i[0] = i64::from(op);
    c.i[1] = i64::from(att);
    c.u[0] = if oid_out.is_null() {
        0
    } else {
        u64::from(unsafe { *oid_out })
    };
    let st = unsafe { c.jt(65, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    if op == 1 || op == 2 {
        let valid_att = c.b[0];
        let int_ok = c.b[1];
        let nn_ok = c.b[2];
        let uoid = c.u[0] as u32;
        if !oid_out.is_null() {
            unsafe { *oid_out = uoid };
        }
        let status = if !valid_att {
            SIFT_JID_NONE
        } else if !int_ok {
            SIFT_JID_NOT_INTEGER
        } else if op == 1 && !nn_ok {
            SIFT_JID_NONE
        } else if uoid != 0 {
            SIFT_JID_OK
        } else {
            SIFT_JID_NONE
        };
        if !status_out.is_null() {
            unsafe { *status_out = status };
        }
    } else {
        if !oid_out.is_null() {
            unsafe { *oid_out = c.u[0] as u32 };
        }
        if !att_out.is_null() {
            unsafe { *att_out = c.i[2] as i16 };
        }
        if !status_out.is_null() {
            unsafe { *status_out = c.i[3] as c_int };
        }
    }
    SiftStatus::Ok
}

pub unsafe fn sift_f2s3_jrnl_sole_unique_cands_try(
    heap: *mut c_void,
    atts_out: *mut *mut i16,
    oids_out: *mut *mut u32,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *atts_out = ptr::null_mut();
        *oids_out = ptr::null_mut();
        *n_out = 0;
        let (raw_oids, nmax) = match collect_index_oids(heap, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut atts: *mut i16 = ptr::null_mut();
        let mut coids: *mut u32 = ptr::null_mut();
        if nmax > 0 {
            atts = match pg_alloc_cur(nmax * size_of::<i16>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(raw_oids.cast());
                    return run_ffi(err, || Err(e));
                }
            };
            coids = match pg_alloc_cur(nmax * size_of::<u32>(), false) {
                Ok(p) => p.cast(),
                Err(e) => {
                    pg_free(atts.cast());
                    pg_free(raw_oids.cast());
                    return run_ffi(err, || Err(e));
                }
            };
        }
        let mut nc: usize = 0;
        for i in 0..nmax {
            let ioid = *raw_oids.add(i);
            let mut c = F2rCall::new();
            c.p[0] = heap;
            c.i[0] = 5;
            c.u[0] = u64::from(ioid);
            let st = c.jt(65, err);
            if st != SiftStatus::Ok {
                if !raw_oids.is_null() {
                    pg_free(raw_oids.cast());
                }
                return st;
            }
            let att = c.i[2] as i16;
            if c.b[0] {
                *atts.add(nc) = att;
                *coids.add(nc) = ioid;
                nc += 1;
            }
        }
        if !raw_oids.is_null() {
            pg_free(raw_oids.cast());
        }
        *atts_out = atts;
        *oids_out = coids;
        *n_out = nc as c_int;
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2s3_jrnl_consumer_key_try(
    journal_oid: u32,
    heap: *mut c_void,
    att_out: *mut i16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *att_out = 0;
        let mut mc = F2rCall::new();
        mc.p[0] = heap;
        mc.i[0] = 6;
        let st = mc.jt(65, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let heap_oid = mc.u[0] as u32;
        let (edges, ne) = match collect_depend_edges(journal_oid, true, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut found: i16 = 0;
        let mut conflict = false;
        for i in 0..ne {
            let e = *edges.add(i);
            let mut cc = F2rCall::new();
            cc.i[0] = 7;
            cc.p[0] = (&raw const e).cast_mut().cast();
            cc.u[0] = u64::from(heap_oid);
            let st = cc.jt(65, err);
            if st != SiftStatus::Ok {
                if !edges.is_null() {
                    pg_free(edges.cast());
                }
                return st;
            }
            if !cc.b[0] {
                continue;
            }
            let (cedges, nce) = match collect_depend_edges(e.rel, false, err) {
                Ok(v) => v,
                Err(st) => {
                    if !edges.is_null() {
                        pg_free(edges.cast());
                    }
                    return st;
                }
            };
            for j in 0..nce {
                let ce = *cedges.add(j);
                if ce.deptype != DEPENDENCY_NORMAL
                    || ce.subid != 0
                    || ce.rel_subid != 0
                    || ce.rel == journal_oid
                {
                    continue;
                }
                let mut ic = F2rCall::new();
                ic.i[0] = 8;
                ic.u[0] = u64::from(ce.rel);
                ic.u[1] = u64::from(heap_oid);
                let st = ic.jt(65, err);
                if st != SiftStatus::Ok {
                    if !cedges.is_null() {
                        pg_free(cedges.cast());
                    }
                    if !edges.is_null() {
                        pg_free(edges.cast());
                    }
                    return st;
                }
                let att = ic.i[2] as i16;
                if ic.i[1] as c_char != RELKIND_INDEX || !ic.b[0] || att == 0 {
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
                pg_free(cedges.cast());
            }
            if conflict {
                break;
            }
        }
        if !edges.is_null() {
            pg_free(edges.cast());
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
        let mut oc = F2rCall::new();
        oc.i[0] = 9;
        oc.u[0] = u64::from(heap_oid);
        let st = oc.jt(65, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let heap = oc.p[0];
        let res = (|| -> Result<(), SiftStatus> {
            let (oids, noids) = collect_index_oids(heap, err)?;
            for i in 0..noids {
                let ioid = *oids.add(i);
                let mut uc = F2rCall::new();
                uc.i[0] = 8;
                uc.u[0] = u64::from(ioid);
                uc.u[1] = u64::from(heap_oid);
                let st = uc.jt(65, err);
                if st != SiftStatus::Ok {
                    pg_free(oids.cast());
                    return Err(st);
                }
                if uc.i[2] as i16 != att {
                    continue;
                }
                let (edges, ne) = match collect_depend_edges(ioid, true, err) {
                    Ok(v) => v,
                    Err(st) => {
                        pg_free(oids.cast());
                        return Err(st);
                    }
                };
                for j in 0..ne {
                    let e = *edges.add(j);
                    if e.deptype != DEPENDENCY_NORMAL || e.subid != 0 || e.rel_subid != 0 {
                        continue;
                    }
                    let mut dc = F2rCall::new();
                    dc.i[0] = 10;
                    dc.p[0] = heap;
                    dc.u[0] = u64::from(e.rel);
                    dc.u[1] = u64::from(heap_oid);
                    dc.i[1] = i64::from(att);
                    let st = dc.jt(65, err);
                    if st != SiftStatus::Ok {
                        pg_free(edges.cast());
                        pg_free(oids.cast());
                        return Err(st);
                    }
                }
                if !edges.is_null() {
                    pg_free(edges.cast());
                }
            }
            if !oids.is_null() {
                pg_free(oids.cast());
            }
            Ok(())
        })();
        let mut cc = F2rCall::new();
        cc.i[0] = 11;
        cc.p[0] = heap;
        cc.jt_void(65);
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

pub unsafe fn sift_f2s3_jrnl_discover_specs_try(
    heap: *mut c_void,
    index_oid: u32,
    lk_out: *mut i16,
    k0_out: *mut i16,
    k1_out: *mut i16,
    sig_out: *mut u32,
    max_out: c_int,
    n_out: *mut c_int,
    ovf_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *n_out = 0;
        *ovf_out = false;
        let (edges, ne) = match collect_depend_edges(index_oid, true, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut n: c_int = 0;
        for i in 0..ne {
            let e = *edges.add(i);
            if e.deptype != DEPENDENCY_NORMAL || e.subid != 0 || e.rel_subid != 0 {
                continue;
            }
            let mut sc = F2rCall::new();
            sc.i[0] = 12;
            sc.p[0] = heap;
            sc.u[0] = u64::from(e.rel);
            let st = sc.jt(65, err);
            if st != SiftStatus::Ok {
                if !edges.is_null() {
                    pg_free(edges.cast());
                }
                return st;
            }
            if sc.b[1] {
                *ovf_out = true;
            }
            if sc.b[0] {
                let lk = sc.i[1] as i16;
                let k0 = sc.i[2] as i16;
                let k1 = sc.i[3] as i16;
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
            pg_free(edges.cast());
        }
        *n_out = n;
        SiftStatus::Ok
    }
}

unsafe fn tuple_map_hash_one(
    heap: *mut c_void,
    index: *mut c_void,
    tup: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    spec: &JournalMapSpec,
    covered_out: *mut bool,
    hash_out: *mut i64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let atts = [spec.lk_attr, spec.key[0], spec.key[1]];
    let mut ptrs = [ptr::null::<c_char>(); 3];
    let mut lens = [0u32; 3];
    let mut detoast = [ptr::null_mut::<c_void>(); 3];
    let mut ok = true;
    if !covered_out.is_null() {
        unsafe { *covered_out = true };
    }
    for i in 0..3 {
        if atts[i] == 0 {
            continue;
        }
        let mut c = F2rCall::new();
        c.p[0] = heap;
        c.p[1] = index;
        c.p[2] = tup;
        c.p[3] = values.cast_mut();
        c.p[4] = isnull.cast_mut().cast();
        c.i[0] = i64::from(atts[i]);
        let st = unsafe { c.jt(69, err) };
        if st != SiftStatus::Ok {
            for p in detoast {
                if !p.is_null() {
                    unsafe { pg_free(p) };
                }
            }
            return Err(st);
        }
        if !c.b[0] {
            if !c.b[1] && !covered_out.is_null() {
                unsafe { *covered_out = false };
            }
            ok = false;
            break;
        }
        ptrs[i] = c.p[5].cast();
        lens[i] = c.u[0] as u32;
        detoast[i] = c.p[6];
    }
    if ok {
        unsafe {
            sift_f2s3_jrnl_test_add(2, 1);
            *hash_out = sift_map_key_hash(
                spec.sig, ptrs[0], lens[0], ptrs[1], lens[1], ptrs[2], lens[2],
            ) as i64;
        }
    }
    for p in detoast {
        if !p.is_null() {
            unsafe { pg_free(p) };
        }
    }
    Ok(ok)
}

pub unsafe fn sift_f2s3_jrnl_tuple_map_hash_try(
    heap: *mut c_void,
    index: *mut c_void,
    tup: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    spec: *const JournalMapSpec,
    covered_out: *mut bool,
    hash_out: *mut i64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        match tuple_map_hash_one(
            heap,
            index,
            tup,
            values,
            isnull,
            &*spec,
            covered_out,
            hash_out,
            err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

pub unsafe fn sift_f2s3_jrnl_ended_keys_try(
    heap: *mut c_void,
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
) -> SiftStatus {
    unsafe {
        *old_null = false;
        *old_ok = false;
        *new_null = false;
        *new_ok = false;
        let mut c = F2rCall::new();
        c.p[0] = heap;
        c.p[1] = old;
        c.p[2] = repl;
        c.i[0] = i64::from(att);
        c.b[0] = !repl.is_null() && (attrs & journal_attr_bit(att)) != 0;
        let st = c.jt(71, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *old_null = c.b[0];
        *old_ok = c.b[1];
        *old_k = c.i[1];
        *new_null = c.b[2];
        *new_ok = c.b[3];
        *new_k = c.i[2];
        *tid_out = c.u[0];
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2s3_jrnl_added_extract_try(
    heap: *mut c_void,
    index: *mut c_void,
    values: *const c_void,
    isnull: *const bool,
    heap_tid: *const c_void,
    key_att: i16,
    has_key: *mut bool,
    key_out: *mut i64,
    tid_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.set_ptrs(&[
        heap,
        index,
        values.cast_mut(),
        isnull.cast_mut().cast(),
        heap_tid.cast_mut(),
    ]);
    c.i[0] = i64::from(key_att);
    let st = unsafe { c.jt(72, err) };
    unsafe {
        *has_key = c.b[0];
        *key_out = c.i[1];
        *tid_out = c.u[0];
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_heap_fetch_map_try(
    heap: *mut c_void,
    heap_tid: *const c_void,
    specs: *const JournalMapSpec,
    nspecs: c_int,
    start_i: c_int,
    has_map_out: *mut bool,
    hashes_out: *mut i64,
    fetch_ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *fetch_ok_out = false;
        sift_f2s3_jrnl_test_add(1, 1);
        let mut tup_buf = [0u64; 8];
        let mut c = F2rCall::new();
        c.p[0] = heap;
        c.p[1] = heap_tid.cast_mut();
        c.p[2] = tup_buf.as_mut_ptr().cast();
        let st = c.jt(70, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let buf = c.i[0];
        let fetched = c.b[0];
        *fetch_ok_out = fetched;
        let mut out_st = SiftStatus::Ok;
        if fetched {
            for i in start_i..nspecs {
                let mut h = 0i64;
                match tuple_map_hash_one(
                    heap,
                    ptr::null_mut(),
                    tup_buf.as_mut_ptr().cast(),
                    ptr::null(),
                    ptr::null(),
                    &*specs.add(i as usize),
                    ptr::null_mut(),
                    &mut h,
                    err,
                ) {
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
            let mut rc = F2rCall::new();
            rc.i[0] = buf;
            rc.b[0] = true;
            rc.jt_void(70);
        }
        out_st
    }
}
