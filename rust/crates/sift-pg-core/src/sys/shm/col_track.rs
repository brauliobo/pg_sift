//! Live C-ABI cutover for `src/col/am/track.c` and `src/col/am/ioss.c` (deleted).

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use std::collections::HashMap;

// ============================================================================
// 1. Trigger-served cache state (`src/col/am/track.c`)
// ============================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColTrackEntry {
    pub trigger: u32,
    pub index: u32,
    pub generation: u64,
    pub ops: *const c_void,
    pub cx: *mut sift_abi::HostMemCtx,
    pub state: *mut c_void,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    #[cfg(feature = "testing")]
    pub muted: bool,
}

impl Default for CColTrackEntry {
    fn default() -> Self {
        Self {
            trigger: 0,
            index: 0,
            generation: 0,
            ops: ptr::null(),
            cx: ptr::null_mut(),
            state: ptr::null_mut(),
            release: None,
            #[cfg(feature = "testing")]
            muted: false,
        }
    }
}

struct TrackCache {
    generation: u64,
    messages: u64,
    entries: HashMap<u32, Box<CColTrackEntry>>,
}

impl TrackCache {
    fn new() -> Self {
        Self {
            generation: 1,
            messages: 0,
            entries: HashMap::new(),
        }
    }
}

thread_local! {
    static TRACK_CACHE: RefCell<TrackCache> = RefCell::new(TrackCache::new());
}

pub extern "C" fn sift_rs_col_track_bump_gen() {
    TRACK_CACHE.with(|cell| {
        cell.borrow_mut().generation += 1;
    });
}

pub extern "C" fn sift_rs_col_track_end_xact() {
    let entries: Vec<Box<CColTrackEntry>> = TRACK_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.entries.drain().map(|(_, v)| v).collect()
    });
    for e in entries {
        if let Some(rel_fn) = e.release {
            // SAFETY: registered release callback is non-throwing.
            unsafe { rel_fn(e.state) };
        }
    }
}

/// Looks up or creates a `CColTrackEntry` for `trigger`, updating generation from `sinval_counter`.
/// Sets `*out_needs_refresh` to `true` when `entry->generation != current_gen`.
///
/// # Safety
/// `out_needs_refresh` and `out_gen` must be valid.
pub unsafe fn sift_rs_col_track_get(
    trigger: u32,
    sinval_counter: u64,
    out_needs_refresh: &mut bool,
    out_gen: &mut u64,
) -> *mut CColTrackEntry {
    TRACK_CACHE.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.messages != sinval_counter {
            st.messages = sinval_counter;
            st.generation += 1;
        }
        let gen_now = st.generation;
        let entry = st.entries.entry(trigger).or_insert_with(|| {
            Box::new(CColTrackEntry {
                trigger,
                ..CColTrackEntry::default()
            })
        });
        let needs = entry.generation != gen_now;
        let ptr: *mut CColTrackEntry = entry.as_mut();
        *out_needs_refresh = needs;
        *out_gen = gen_now;
        ptr
    })
}

// ============================================================================
// 2. Index-Only Scan Want registry (`src/col/am/ioss.c`)
// ============================================================================

struct IossState {
    pending: Vec<*mut c_void>,
    cur: *mut c_void,
}

thread_local! {
    static IOSS: RefCell<IossState> = const {
        RefCell::new(IossState {
            pending: Vec::new(),
            cur: ptr::null_mut(),
        })
    };
}

pub extern "C" fn sift_rs_ioss_add(w: *mut c_void) {
    IOSS.with(|cell| cell.borrow_mut().pending.push(w));
}

pub extern "C" fn sift_rs_ioss_remove(w: *mut c_void) {
    IOSS.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(pos) = st.pending.iter().position(|&x| x == w) {
            st.pending.remove(pos);
        }
    });
}

/// Finds and removes the pending `IossWant` whose `ps` matches `target_ps`.
///
/// # Safety
/// `get_ps` must be non-throwing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ioss_take_for_ps(
    target_ps: *mut c_void,
    get_ps: unsafe extern "C" fn(*const c_void) -> *mut c_void,
) -> *mut c_void {
    IOSS.with(|cell| {
        let mut st = cell.borrow_mut();
        let mut found_idx: Option<usize> = None;
        for (i, &w) in st.pending.iter().enumerate() {
            // SAFETY: `w` is a live `IossWant` pointer; `get_ps` reads `w->ps`.
            if unsafe { get_ps(w) } == target_ps {
                found_idx = Some(i);
            }
        }
        found_idx.map_or(ptr::null_mut(), |i| st.pending.remove(i))
    })
}

pub extern "C" fn sift_rs_ioss_swap_cur(next: *mut c_void) -> *mut c_void {
    IOSS.with(|cell| {
        let mut st = cell.borrow_mut();
        let prev = st.cur;
        st.cur = next;
        prev
    })
}

pub extern "C" fn sift_rs_ioss_cur() -> *mut c_void {
    IOSS.with(|cell| cell.borrow().cur)
}

pub fn sift_rs_ioss_pending_len() -> i32 {
    IOSS.with(|cell| cell.borrow().pending.len() as i32)
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftFnTbl16C([*const core::ffi::c_void; 6]);
unsafe impl Sync for SiftFnTbl16C {}

#[unsafe(no_mangle)]
pub static sift_fn_tbl_16_col_am_rest: SiftFnTbl16C = SiftFnTbl16C([
    sift_rs_col_track_bump_gen as *const core::ffi::c_void,
    sift_rs_col_track_end_xact as *const core::ffi::c_void,
    sift_rs_ioss_add as *const core::ffi::c_void,
    sift_rs_ioss_remove as *const core::ffi::c_void,
    sift_rs_ioss_swap_cur as *const core::ffi::c_void,
    sift_rs_ioss_cur as *const core::ffi::c_void,
]);
