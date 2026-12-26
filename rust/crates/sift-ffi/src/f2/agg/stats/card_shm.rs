//! C-ABI FFI cutover for `src/col/f2/agg/card_shm.c` (`col/f2/agg/card_int.h`):
//! Shared-memory seqlock cache for Format 2.0 planner card summaries.

pub(crate) use crate::f2::agg::leaf::ops::{
    sift_f2e_pg_card_shm_alloc_view, sift_f2e_pg_card_shm_alloc_zones, sift_f2e_pg_card_shm_attach,
    sift_f2e_pg_card_shm_export_view, sift_f2e_pg_card_shm_make_key_inputs,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering, fence};

use crate::f2::agg::stats::card_mstats::{CSiftCardJoint, CSiftColCardStats, SIFT_CARD_JOINT_MAX};
use crate::f2::agg::stats::colstat::CRelFileLocator;
use crate::f2::agg::stats::synopsis::CSiftCardPartition;

use crate::f2::agg::consts::SIFT_AGG_CARD_PARTS;
const CARD_SHM_SLOTS: usize = 16;
const CARD_SHM_MAX_COLS: usize = 64;
const CARD_SHM_MAX_ZCOLS: usize = 16;
const CARD_SHM_MAX_PARTS: usize = 128;

use crate::f2::consts::SIFT_CARD_SAMPLE_GRANULES;

/// C-ABI mirror of `CardShmKey` (`src/col/f2/agg/card_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CCardShmKey {
    pub locator: CRelFileLocator,
    pub manifest_version: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub first_part_gen: u64,
    pub first_header_blk: u32,
    pub schema_hash: u32,
    pub npartitions: u32,
    pub total_parts: u32,
    pub is_table: bool,
    pub timed: bool,
    pub has_l0: bool,
    pub pad: u8,
}

const _: () = assert!(size_of::<CCardShmKey>() == 80);

/// C-ABI mirror of `SiftSampleGranule` (`src/agg/cost/card_est.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftSampleGranule {
    pub part_idx: u32,
    pub nrows: u16,
    pub pad: u16,
    pub weight: f32,
    pub pad2: u32,
    pub tid_min: u64,
    pub tid_max: u64,
}

use sift_abi::SiftErrBuf;
use sift_abi::ffi::CSiftCardZone;

/// C-ABI mirror of `SiftPlanCardPart` (`src/col/f2/cache.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CardShmData {
    total_live_rows: u64,
    total_granules: u64,
    total_bytes: u64,
    represented_rows: u64,
    ncols: u32,
    nparts: u32,
    nfiles: u32,
    n_sample: u32,
    nchosen: u32,
    granules: u32,
    stride: u32,
    nsampled: c_int,
    all_parts: bool,
    n_zcols: u8,
    col_loaded: [u8; CARD_SHM_MAX_COLS],
    col_zslot: [i8; CARD_SHM_MAX_COLS],
    cols: [CSiftColCardStats; CARD_SHM_MAX_COLS],
    parts: [CSiftCardPartition; CARD_SHM_MAX_PARTS],
    sample: [CSiftSampleGranule; SIFT_CARD_SAMPLE_GRANULES],
    col_zones: [[CSiftCardZone; SIFT_CARD_SAMPLE_GRANULES]; CARD_SHM_MAX_ZCOLS],
    n_joints: u32,
    joints: [CSiftCardJoint; SIFT_CARD_JOINT_MAX],
    sampled: [CSiftPlanCardPart; SIFT_AGG_CARD_PARTS],
}

#[repr(C)]
struct CardShmSlot {
    seq: AtomicU32,
    key: CCardShmKey,
    data: CardShmData,
}

#[repr(C)]
struct CardShm {
    next_victim: AtomicU32,
    slots: [CardShmSlot; CARD_SHM_SLOTS],
}

/// Extracted `F2CardView` snapshot for `card_shm_store` / `card_shm_update_col`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCardShmViewExport {
    pub total_live_rows: u64,
    pub total_granules: u64,
    pub total_bytes: u64,
    pub represented_rows: u64,
    pub ncols: u32,
    pub nparts: u32,
    pub nfiles: u32,
    pub n_sample: u32,
    pub nchosen: u32,
    pub granules: u32,
    pub stride: u32,
    pub all_parts: bool,
    pub n_joints: u32,
    pub shm_key: CCardShmKey,
    pub cols: *const CSiftColCardStats,
    pub parts: *const CSiftCardPartition,
    pub sample: *const CSiftSampleGranule,
    pub joints: *const CSiftCardJoint,
    pub col_loaded: *const u8,
    pub col_zones: *const *const CSiftCardZone,
}

impl Default for CCardShmViewExport {
    fn default() -> Self {
        Self {
            total_live_rows: 0,
            total_granules: 0,
            total_bytes: 0,
            represented_rows: 0,
            ncols: 0,
            nparts: 0,
            nfiles: 0,
            n_sample: 0,
            nchosen: 0,
            granules: 0,
            stride: 0,
            all_parts: false,
            n_joints: 0,
            shm_key: CCardShmKey::default(),
            cols: ptr::null(),
            parts: ptr::null(),
            sample: ptr::null(),
            joints: ptr::null(),
            col_loaded: ptr::null(),
            col_zones: ptr::null(),
        }
    }
}

/// Output pointers for populating a freshly allocated `F2CardView` during `card_shm_load`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCardShmViewImport {
    pub view: *mut c_void,
    pub cols: *mut CSiftColCardStats,
    pub parts: *mut CSiftCardPartition,
    pub sample: *mut CSiftSampleGranule,
    pub joints: *mut CSiftCardJoint,
    pub col_loaded: *mut u8,
    pub col_zones: *mut *const CSiftCardZone,
}

impl Default for CCardShmViewImport {
    fn default() -> Self {
        Self {
            view: ptr::null_mut(),
            cols: ptr::null_mut(),
            parts: ptr::null_mut(),
            sample: ptr::null_mut(),
            joints: ptr::null_mut(),
            col_loaded: ptr::null_mut(),
            col_zones: ptr::null_mut(),
        }
    }
}

static CARD_SHM_PTR: AtomicPtr<CardShm> = AtomicPtr::new(ptr::null_mut());
static CARD_SHM_FAILED: AtomicBool = AtomicBool::new(false);

unsafe fn card_shm_get(rel: *mut c_void) -> *mut CardShm {
    let p = CARD_SHM_PTR.load(Ordering::Relaxed);
    if !p.is_null() {
        return p;
    }
    if CARD_SHM_FAILED.load(Ordering::Relaxed) {
        return ptr::null_mut();
    }
    let mut failed = false;
    // SAFETY: attaches DSM segment of `size_of::<CardShm>()` bytes.
    let attached = unsafe {
        sift_f2e_pg_card_shm_attach(
            rel,
            size_of::<CardShm>(),
            &mut failed,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
    .cast::<CardShm>();
    if failed {
        CARD_SHM_FAILED.store(true, Ordering::Relaxed);
    }
    if !attached.is_null() {
        CARD_SHM_PTR.store(attached, Ordering::Relaxed);
    }
    attached
}

fn card_shm_key_eq(a: &CCardShmKey, b: &CCardShmKey) -> bool {
    // Byte-for-byte comparison matching C `memcmp(a, b, sizeof(*a)) == 0`.
    let n = size_of::<CCardShmKey>();
    // SAFETY: `CCardShmKey` is a plain `#[repr(C)]` struct with zeroed padding.
    unsafe {
        core::slice::from_raw_parts((a as *const CCardShmKey).cast::<u8>(), n)
            == core::slice::from_raw_parts((b as *const CCardShmKey).cast::<u8>(), n)
    }
}

fn card_shm_find_slot(shm: &CardShm, key: &CCardShmKey, for_store: bool) -> c_int {
    let mut empty: c_int = -1;
    for i in 0..CARD_SHM_SLOTS {
        let sl = &shm.slots[i];
        let s1 = sl.seq.load(Ordering::Acquire);
        if s1 == 0 {
            if empty < 0 {
                empty = i as c_int;
            }
            continue;
        }
        if (s1 & 1) != 0 {
            continue;
        }
        // SAFETY: seqlock read validated by re-checking `sl.seq == s1` after acquire fence.
        let k = unsafe { ptr::read_volatile(&raw const sl.key) };
        fence(Ordering::Acquire);
        if sl.seq.load(Ordering::Relaxed) == s1 && card_shm_key_eq(&k, key) {
            return i as c_int;
        }
    }
    if !for_store {
        return -1;
    }
    if empty >= 0 {
        empty
    } else {
        (shm.next_victim.fetch_add(1, Ordering::Relaxed) as usize % CARD_SHM_SLOTS) as c_int
    }
}

/// Build a shared-memory lookup key for a relation's planner card view.
///
/// # Safety
/// `rel`, `cr`, `plan`, and `out` must be valid pointers.
pub(crate) unsafe fn card_shm_make_key_impl(
    rel: *mut c_void,
    cr: *const c_void,
    is_table: bool,
    plan: *const c_void,
    has_l0: bool,
    out: *mut CCardShmKey,
) -> bool {
    let mut slabs_in_mem = false;
    let mut ncols: c_int = 0;
    let mut timed = false;
    let mut schema_hash = 0u32;
    let mut npartitions: c_int = 0;
    let mut locator = CRelFileLocator::default();
    let mut manifest_version = 0u64;
    let mut total_rows = 0u64;
    let mut total_dead = 0u64;
    let mut total_bytes = 0u64;
    let mut first_gen = 0u64;
    let mut first_blk = 0u32;
    let mut total_parts = 0u32;
    // SAFETY: extracts inputs from valid C pointers.
    unsafe {
        sift_f2e_pg_card_shm_make_key_inputs(
            rel,
            cr,
            plan,
            &mut slabs_in_mem,
            &mut ncols,
            &mut timed,
            &mut schema_hash,
            &mut npartitions,
            &mut locator,
            &mut manifest_version,
            &mut total_rows,
            &mut total_dead,
            &mut total_bytes,
            &mut first_gen,
            &mut first_blk,
            &mut total_parts,
        );
    }
    if slabs_in_mem
        || ncols <= 0
        || (ncols as usize) > CARD_SHM_MAX_COLS
        || npartitions < 0
        || (npartitions as usize) > CARD_SHM_MAX_PARTS
    {
        return false;
    }
    // SAFETY: zero-init `out` so any padding bytes are deterministic.
    unsafe {
        ptr::write_bytes(out, 0, 1);
        *out = CCardShmKey {
            locator,
            manifest_version,
            total_rows,
            total_dead,
            total_bytes,
            first_part_gen: first_gen,
            first_header_blk: first_blk,
            schema_hash,
            npartitions: npartitions as u32,
            total_parts,
            is_table,
            timed,
            has_l0,
            pad: 0,
        };
    }
    true
}

/// Load a cached planner card view from shared memory if present and consistent.
///
/// # Safety
/// `rel`, `key`, `card_cx`, `sampled`, and `nsampled` must be valid pointers.
pub(crate) unsafe fn card_shm_load_impl(
    rel: *mut c_void,
    key: *const CCardShmKey,
    card_cx: *mut c_void,
    sampled: *mut CSiftPlanCardPart,
    nsampled: *mut c_int,
) -> *mut c_void {
    // SAFETY: attaches DSM.
    let shm_ptr = unsafe { card_shm_get(rel) };
    if shm_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `shm_ptr` and `key` are valid.
    let shm = unsafe { &*shm_ptr };
    // SAFETY: `key` is valid.
    let key_ref = unsafe { &*key };
    let idx = card_shm_find_slot(shm, key_ref, false);
    if idx < 0 {
        return ptr::null_mut();
    }
    let sl = &shm.slots[idx as usize];
    let s1 = sl.seq.load(Ordering::Acquire);
    if s1 == 0 || (s1 & 1) != 0 {
        return ptr::null_mut();
    }
    let mut copy = Box::<CardShmData>::new_uninit();
    // SAFETY: seqlock snapshot copy validated before reading any field.
    let k = unsafe { ptr::read_volatile(&raw const sl.key) };
    // SAFETY: byte copy of shared struct into heap buffer; torn reads rejected by seq check below.
    unsafe {
        ptr::copy_nonoverlapping(
            (&raw const sl.data).cast::<u8>(),
            copy.as_mut_ptr().cast::<u8>(),
            size_of::<CardShmData>(),
        );
    }
    fence(Ordering::Acquire);
    if sl.seq.load(Ordering::Relaxed) != s1 || !card_shm_key_eq(&k, key_ref) {
        return ptr::null_mut();
    }
    // SAFETY: seqlock sequence matched (even, unchanged), so `copy` is a consistent initialized snapshot.
    let copy = unsafe { copy.assume_init() };
    if (copy.ncols as usize) > CARD_SHM_MAX_COLS
        || (copy.nparts as usize) > CARD_SHM_MAX_PARTS
        || (copy.n_sample as usize) > SIFT_CARD_SAMPLE_GRANULES
    {
        return ptr::null_mut();
    }

    let n_joints = copy.n_joints.min(SIFT_CARD_JOINT_MAX as u32);
    let mut imp = CCardShmViewImport::default();
    // SAFETY: allocates `F2CardView` in `card_cx`.
    unsafe {
        sift_f2e_pg_card_shm_alloc_view(
            rel,
            card_cx,
            key_ref,
            copy.total_live_rows,
            copy.total_granules,
            copy.total_bytes,
            copy.represented_rows,
            copy.ncols,
            copy.nparts,
            copy.nfiles,
            copy.n_sample,
            copy.nchosen,
            copy.granules,
            copy.stride,
            copy.all_parts,
            n_joints,
            &mut imp,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
    }
    if imp.view.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: copies validated arrays into `imp` buffers owned by `card_cx`.
    unsafe {
        if n_joints > 0 && !imp.joints.is_null() {
            ptr::copy_nonoverlapping(copy.joints.as_ptr(), imp.joints, n_joints as usize);
        }
        if copy.ncols > 0 {
            ptr::copy_nonoverlapping(copy.cols.as_ptr(), imp.cols, copy.ncols as usize);
            ptr::copy_nonoverlapping(
                copy.col_loaded.as_ptr(),
                imp.col_loaded,
                copy.ncols as usize,
            );
        }
        if copy.nparts > 0 {
            ptr::copy_nonoverlapping(copy.parts.as_ptr(), imp.parts, copy.nparts as usize);
        }
        if copy.n_sample > 0 {
            ptr::copy_nonoverlapping(copy.sample.as_ptr(), imp.sample, copy.n_sample as usize);
            for c in 0..(copy.ncols as usize) {
                let zs = copy.col_zslot[c];
                if zs >= 0 && (zs as usize) < CARD_SHM_MAX_ZCOLS {
                    let cz = sift_f2e_pg_card_shm_alloc_zones(
                        card_cx,
                        copy.n_sample,
                        copy.col_zones[zs as usize].as_ptr(),
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    );
                    *imp.col_zones.add(c) = cz;
                }
            }
        }
        let ns = copy.nsampled.clamp(0, SIFT_AGG_CARD_PARTS as c_int);
        *nsampled = ns;
        if ns > 0 {
            ptr::copy_nonoverlapping(copy.sampled.as_ptr(), sampled, ns as usize);
        }
    }
    imp.view
}

/// Store a planner card view snapshot into shared memory.
///
/// # Safety
/// `rel`, `key`, `fv`, and `sampled` (when `nsampled > 0`) must be valid pointers.
pub(crate) unsafe fn card_shm_store_impl(
    rel: *mut c_void,
    key: *const CCardShmKey,
    fv: *const c_void,
    sampled: *const CSiftPlanCardPart,
    nsampled: c_int,
) {
    // SAFETY: attaches DSM.
    let shm_ptr = unsafe { card_shm_get(rel) };
    if shm_ptr.is_null() {
        return;
    }
    let mut exp = CCardShmViewExport::default();
    // SAFETY: extracts `F2CardView` fields.
    unsafe { sift_f2e_pg_card_shm_export_view(fv, &mut exp) };
    if (exp.ncols as usize) > CARD_SHM_MAX_COLS
        || (exp.nparts as usize) > CARD_SHM_MAX_PARTS
        || (exp.n_sample as usize) > SIFT_CARD_SAMPLE_GRANULES
    {
        return;
    }
    // SAFETY: `shm_ptr` and `key` are valid.
    let shm = unsafe { &mut *shm_ptr };
    // SAFETY: `key` is valid.
    let key_ref = unsafe { &*key };
    let idx = card_shm_find_slot(shm, key_ref, true) as usize;
    let sl = &mut shm.slots[idx];
    let s = sl.seq.load(Ordering::Relaxed);
    if (s & 1) != 0
        || sl
            .seq
            .compare_exchange(s, s.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    fence(Ordering::Release);
    sl.key = *key_ref;
    sl.data.total_live_rows = exp.total_live_rows;
    sl.data.total_granules = exp.total_granules;
    sl.data.total_bytes = exp.total_bytes;
    sl.data.represented_rows = exp.represented_rows;
    sl.data.ncols = exp.ncols;
    sl.data.nparts = exp.nparts;
    sl.data.nfiles = exp.nfiles;
    sl.data.n_sample = exp.n_sample;
    sl.data.nchosen = exp.nchosen;
    sl.data.granules = exp.granules;
    sl.data.stride = exp.stride;
    sl.data.nsampled = nsampled.clamp(0, SIFT_AGG_CARD_PARTS as c_int);
    sl.data.all_parts = exp.all_parts;
    sl.data.n_zcols = 0;
    sl.data.n_joints = exp.n_joints.min(SIFT_CARD_JOINT_MAX as u32);
    // SAFETY: copies bounded slices from `exp` and `sampled`.
    unsafe {
        if sl.data.n_joints > 0 && !exp.joints.is_null() {
            ptr::copy_nonoverlapping(
                exp.joints,
                sl.data.joints.as_mut_ptr(),
                sl.data.n_joints as usize,
            );
        }
        sl.data.col_loaded.fill(0);
        if exp.ncols > 0 {
            ptr::copy_nonoverlapping(
                exp.col_loaded,
                sl.data.col_loaded.as_mut_ptr(),
                exp.ncols as usize,
            );
            ptr::copy_nonoverlapping(exp.cols, sl.data.cols.as_mut_ptr(), exp.ncols as usize);
        }
        sl.data.col_zslot.fill(-1);
        if exp.nparts > 0 {
            ptr::copy_nonoverlapping(exp.parts, sl.data.parts.as_mut_ptr(), exp.nparts as usize);
        }
        if exp.n_sample > 0 {
            ptr::copy_nonoverlapping(
                exp.sample,
                sl.data.sample.as_mut_ptr(),
                exp.n_sample as usize,
            );
        }
        if sl.data.nsampled > 0 && !sampled.is_null() {
            ptr::copy_nonoverlapping(
                sampled,
                sl.data.sampled.as_mut_ptr(),
                sl.data.nsampled as usize,
            );
        }
    }
    fence(Ordering::Release);
    let next_seq = s.wrapping_add(2);
    sl.seq
        .store(if next_seq == 0 { 2 } else { next_seq }, Ordering::Release);
}

/// Update a single lazily loaded column's stats and zones in shared memory.
///
/// # Safety
/// `rel` and `fv` must be valid pointers.
pub(crate) unsafe fn card_shm_update_col_impl(rel: *mut c_void, fv: *const c_void, col: u32) {
    // SAFETY: attaches DSM.
    let shm_ptr = unsafe { card_shm_get(rel) };
    if shm_ptr.is_null() || (col as usize) >= CARD_SHM_MAX_COLS {
        return;
    }
    let mut exp = CCardShmViewExport::default();
    // SAFETY: extracts `F2CardView` fields.
    unsafe { sift_f2e_pg_card_shm_export_view(fv, &mut exp) };
    if (exp.n_sample as usize) > SIFT_CARD_SAMPLE_GRANULES {
        return;
    }
    // SAFETY: `shm_ptr` is valid.
    let shm = unsafe { &mut *shm_ptr };
    let idx = card_shm_find_slot(shm, &exp.shm_key, false);
    if idx < 0 {
        return;
    }
    let sl = &mut shm.slots[idx as usize];
    let s1 = sl.seq.load(Ordering::Relaxed);
    if s1 == 0
        || (s1 & 1) != 0
        || sl
            .seq
            .compare_exchange(s1, s1.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    fence(Ordering::Release);
    if card_shm_key_eq(&sl.key, &exp.shm_key) && col < sl.data.ncols {
        let c = col as usize;
        // SAFETY: `col < sl.data.ncols <= CARD_SHM_MAX_COLS` and `exp.cols`/`exp.col_zones` cover `col`.
        unsafe {
            sl.data.cols[c] = *exp.cols.add(c);
            sl.data.col_loaded[c] = 1;
            let cz = *exp.col_zones.add(c);
            if !cz.is_null() && sl.data.n_sample > 0 && sl.data.n_sample == exp.n_sample {
                let mut zs = sl.data.col_zslot[c];
                if zs < 0 && (sl.data.n_zcols as usize) < CARD_SHM_MAX_ZCOLS {
                    zs = sl.data.n_zcols as i8;
                    sl.data.col_zslot[c] = zs;
                    sl.data.n_zcols += 1;
                }
                if zs >= 0 {
                    ptr::copy_nonoverlapping(
                        cz,
                        sl.data.col_zones[zs as usize].as_mut_ptr(),
                        sl.data.n_sample as usize,
                    );
                }
            }
        }
    }
    fence(Ordering::Release);
    let next_seq = s1.wrapping_add(2);
    sl.seq
        .store(if next_seq == 0 { 2 } else { next_seq }, Ordering::Release);
}
