//! Live C-ABI cutover for `src/col/keystore/run.c` read/lookup/word-codes paths,
//! backed by `sift-keystore`.

use crate::guard::host_try;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_keystore::VRunHead;
use sift_keystore::run_ops::{
    KsSegMeta, build_word_slots, collect_epoch_runs, find_run_for_code, probe_word_slots,
    vrun_head_matches, word_slot_capacity,
};
use sift_keystore::view::RunKey;

use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f1_ct_ffi::ks_view::{
    KS_VISIT_REFRESH_RUNS, KS_VISIT_WORD_CODES, RsKeyStore, sift_rs_ks_view_drop,
};
use crate::r3_f1_ct_ffi::{CSiftSegEntry, corrupt_other_err, err_from_buf, pg_alloc, pg_free};

pub(crate) const VRUN_HEAD_SIZE: usize = VRunHead::WIRE_SIZE;
pub(crate) const CDICT_HEADER_U32S: usize = 4;
const CDICT_HEADER_BYTES: usize = CDICT_HEADER_U32S * 4;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CDictInfo {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub stored_order: bool,
    pub nbytes: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CDirSnapView {
    pub snap: *mut c_void,
    pub segs: *const CSiftSegEntry,
    pub nsegs: i32,
    pub version: u32,
}

use crate::agg2_planner_ffi::col_scope_keys::sift_member_hash_bytes;

#[inline]
pub(crate) unsafe fn sift_cdict_str(
    dict: *const c_void,
    code: u32,
    len_out: *mut u32,
) -> *const c_char {
    // SAFETY: caller upholds `sift_cdict_str` pointer contract.
    unsafe { crate::am_table_ffi::f1_dict_order::sift_cdict_str(dict.cast(), code, len_out) }
}

#[inline]
pub(crate) unsafe fn sift_cdict_find_ordered(dict: *mut c_void, s: *const c_char, len: u32) -> i64 {
    // SAFETY: caller upholds `sift_cdict_find_ordered` pointer contract.
    unsafe { crate::am_table_ffi::f1_dict_order::sift_cdict_find_ordered(dict.cast(), s, len) }
}

fn sift_cache_room(bytes: usize) -> bool {
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `ok` and `eb` are valid stack locals.
    let st = unsafe {
        crate::r3_core_ffi::cachebudget_evict::sift_rs_r3_cache_room(bytes, &mut ok, &mut eb)
    };
    st == SiftStatus::Ok && ok
}

unsafe extern "C" {
    pub(crate) fn sift_ks_visit(which: i32);
    fn sift_ks_open_rel_try(
        store: u32,
        lock: i32,
        rel_out: *mut *mut c_void,
        view_cx_out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_own_view(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_close_rel_try(
        rel: *mut c_void,
        view_cx: *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_rel_info(
        rel: *mut c_void,
        oid_out: *mut u32,
        file_out: *mut u32,
        name_buf: *mut u8,
        name_cap: usize,
    );
    fn sift_ks_rel_uninitialized_try(
        rel: *mut c_void,
        out_uninit: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_dir_read_try(
        rel: *mut c_void,
        empty: bool,
        out: *mut CDirSnapView,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_ks_dir_free(snap: *mut c_void);
    fn sift_ks_read_run_try(
        rel: *mut c_void,
        entry: *const CSiftSegEntry,
        view_cx: *mut HostMemCtx,
        vhead_out: *mut [u8; VRUN_HEAD_SIZE],
        cdict_hdr_out: *mut [u32; CDICT_HEADER_U32S],
        dict_out: *mut *mut c_void,
        dict_info_out: *mut CDictInfo,
        admitted_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_ks_cdict_info(dict: *const c_void, out: *mut CDictInfo);
    fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_member_hash_bits() -> i32;
    fn sift_ks_cache_resync_commit(mcxt: *mut HostMemCtx) -> bool;
    fn sift_ks_repalloc_try(
        ptr: *mut c_void,
        bytes: usize,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) unsafe fn sift_ks_mcxt_delete(cx: *mut HostMemCtx) {
    let mut eb = SiftErrBuf::uninit_header();
    // SAFETY: `cx` is null or valid `MemoryContext`; `sift_host_pg_mcxt_delete` uses `SIFT_HOST_TRY`.
    let _ = unsafe { sift_host_pg_mcxt_delete(cx, eb.as_mut_ptr()) };
}

pub(crate) fn rel_name(rel: *mut c_void) -> String {
    let mut oid = 0u32;
    let mut file = 0u32;
    let mut buf = [0u8; 128];
    // SAFETY: reads relation identity and name into stack buffer.
    unsafe { sift_ks_rel_info(rel, &mut oid, &mut file, buf.as_mut_ptr(), buf.len()) };
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn rel_key(rel: *mut c_void, epoch: u64, generation: u64) -> RunKey {
    let mut oid = 0u32;
    let mut file = 0u32;
    let mut buf = [0u8; 1];
    // SAFETY: reads OID and relNumber.
    unsafe { sift_ks_rel_info(rel, &mut oid, &mut file, buf.as_mut_ptr(), 0) };
    RunKey {
        epoch,
        generation,
        store_oid: oid,
        rel_file: file,
    }
}

pub(crate) fn ks_corrupt(rel: *mut c_void, what: &str) -> sift_host::SiftError {
    corrupt_other_err(format!("scope key store \"{}\": {what}", rel_name(rel)))
}

impl KsSegMeta for CSiftSegEntry {
    #[inline]
    fn ks_kind(&self) -> u8 {
        self.kind
    }
    #[inline]
    fn ks_epoch(&self) -> u64 {
        u64::from(self.reserved)
    }
    #[inline]
    fn ks_base(&self) -> u64 {
        self.sum_dl
    }
    #[inline]
    fn ks_ndocs(&self) -> u64 {
        self.ndocs
    }
}

pub(crate) fn dir_runs(
    rel: *mut c_void,
    segs: &[CSiftSegEntry],
    epoch: u64,
) -> Result<Vec<CSiftSegEntry>, sift_host::SiftError> {
    collect_epoch_runs(segs, epoch).map_err(|msg| ks_corrupt(rel, msg))
}

pub(crate) fn is_uninitialized(ks: &RsKeyStore) -> Result<bool, sift_host::SiftError> {
    if ks.total != 0 {
        return Ok(false);
    }
    let mut uninit = false;
    // SAFETY: SIFT_HOST_TRY-guarded check.
    host_try(|eb| unsafe { sift_ks_rel_uninitialized_try(ks.rel, &mut uninit, eb) })?;
    Ok(uninit)
}

pub(crate) fn refresh_view(ks: &mut RsKeyStore) -> Result<CDirSnapView, sift_host::SiftError> {
    let empty = is_uninitialized(ks)?;
    let mut snap = CDirSnapView {
        snap: ptr::null_mut(),
        segs: ptr::null(),
        nsegs: 0,
        version: 0,
    };
    // SAFETY: reads directory snapshot under SIFT_HOST_TRY.
    host_try(|eb| unsafe { sift_ks_dir_read_try(ks.rel, empty, &mut snap, eb) })?;
    if !ks.has_runs || ks.version != snap.version {
        // SAFETY: `snap.segs` holds `snap.nsegs` entries.
        let segs = unsafe { opt_slice(snap.segs, snap.nsegs.max(0) as usize) };
        let runs = match dir_runs(ks.rel, segs, ks.epoch) {
            Ok(r) => r,
            Err(e) => {
                // SAFETY: frees snapshot before returning error.
                unsafe { sift_ks_dir_free(snap.snap) };
                return Err(e);
            }
        };
        // SAFETY: increments backend visit counter.
        unsafe { sift_ks_visit(KS_VISIT_REFRESH_RUNS) };
        ks.total = runs.last().map_or(0, |r| r.sum_dl + r.ndocs);
        ks.runs = runs;
        ks.has_runs = true;
        ks.version = snap.version;
    }
    Ok(snap)
}

pub(crate) fn load_run(
    ks: &mut RsKeyStore,
    e: &CSiftSegEntry,
) -> Result<*mut c_void, sift_host::SiftError> {
    let key = rel_key(ks.rel, ks.epoch, e.generation);
    let cached = ks.get_cached(key);
    if !cached.is_null() {
        return Ok(cached);
    }
    if e.bytes < (VRUN_HEAD_SIZE + CDICT_HEADER_BYTES) as u64 {
        return Err(ks_corrupt(ks.rel, "a run is shorter than its header"));
    }
    let mut vhead_bytes = [0u8; VRUN_HEAD_SIZE];
    let mut cdict_hdr = [0u32; CDICT_HEADER_U32S];
    let mut dict: *mut c_void = ptr::null_mut();
    let mut info = CDictInfo {
        mcxt: ptr::null_mut(),
        n: 0,
        stored_order: false,
        nbytes: 0,
    };
    let mut admitted = false;
    // SAFETY: reads and parses run stream under SIFT_HOST_TRY.
    host_try(|eb| unsafe {
        sift_ks_read_run_try(
            ks.rel,
            e,
            ks.view_cx,
            &mut vhead_bytes,
            &mut cdict_hdr,
            &mut dict,
            &mut info,
            &mut admitted,
            eb,
        )
    })?;
    let head = VRunHead::decode(&vhead_bytes)
        .map_err(|_| ks_corrupt(ks.rel, "a run does not match its directory entry"))?;
    if !vrun_head_matches(&head, ks.epoch, e.sum_dl, e.ndocs) {
        if !info.mcxt.is_null() {
            // SAFETY: frees parsed context on corruption.
            unsafe { sift_ks_mcxt_delete(info.mcxt) };
        }
        return Err(ks_corrupt(
            ks.rel,
            "a run does not match its directory entry",
        ));
    }
    if dict.is_null() || info.n != head.n || !info.stored_order {
        if !info.mcxt.is_null() {
            // SAFETY: frees parsed context on corruption.
            unsafe { sift_ks_mcxt_delete(info.mcxt) };
        }
        return Err(ks_corrupt(ks.rel, "a run does not parse"));
    }
    // SAFETY: `dict` and `info.mcxt` are valid PG pointers from `sift_ks_read_run_try`.
    unsafe { ks.put_cached(key, dict, info.mcxt, admitted) };
    Ok(dict)
}

pub(crate) fn get_string(
    ks: &mut RsKeyStore,
    code: u32,
    len_out: &mut u32,
) -> Result<*const c_char, sift_host::SiftError> {
    if u64::from(code) >= ks.total {
        let snap = refresh_view(ks)?;
        // SAFETY: frees directory snapshot.
        unsafe { sift_ks_dir_free(snap.snap) };
    }
    if u64::from(code) >= ks.total {
        return Err(ks_corrupt(ks.rel, "a code is past the codes of the store"));
    }
    let idx = find_run_for_code(&ks.runs, u64::from(code));
    let e = ks.runs[idx];
    let dict = load_run(ks, &e)?;
    let local = (u64::from(code) - e.sum_dl) as u32;
    // SAFETY: `dict` is valid and `local < dict.n`.
    Ok(unsafe { sift_cdict_str(dict, local, len_out) })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_open_epoch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_open_epoch(
    store: u32,
    lock: i32,
    epoch: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rel: *mut c_void = ptr::null_mut();
        let mut view_cx: *mut HostMemCtx = ptr::null_mut();
        // SAFETY: opens relation and creates view MemoryContext under SIFT_HOST_TRY.
        host_try(|eb| unsafe { sift_ks_open_rel_try(store, lock, &mut rel, &mut view_cx, eb) })?;
        let ks = Box::into_raw(Box::new(RsKeyStore::new(rel, view_cx, epoch))).cast::<c_void>();
        let mut eb2 = SiftErrBuf::zeroed();
        // SAFETY: registers cleanup callback on `view_cx` so abort drops `RsKeyStore`.
        let st2 = unsafe { sift_ks_own_view(view_cx, ks, sift_rs_ks_view_drop, &mut eb2) };
        if st2 != SiftStatus::Ok {
            // SAFETY: callback registration failed; drop Box and close relation.
            unsafe {
                sift_rs_ks_view_drop(ks);
                let mut eb3 = SiftErrBuf::zeroed();
                let _ = sift_ks_close_rel_try(rel, view_cx, &mut eb3);
            }
            return Err(err_from_buf(st2, &eb2));
        }
        // SAFETY: `out` is writable.
        unsafe { *out = ks };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_close`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_close(ks_ptr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        if ks_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: `ks_ptr` is a live `RsKeyStore` owned by `view_cx`.
        let (rel, view_cx) = unsafe {
            let ks = &*ks_ptr.cast::<RsKeyStore>();
            (ks.rel, ks.view_cx)
        };
        // SAFETY: deletes `view_cx` (triggering `sift_rs_ks_view_drop`) and closes `rel`.
        host_try(|eb| unsafe { sift_ks_close_rel_try(rel, view_cx, eb) })
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_refresh`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_refresh(
    ks_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ks_ptr` is a valid `RsKeyStore`.
        let ks = unsafe { &mut *ks_ptr.cast::<RsKeyStore>() };
        let snap = refresh_view(ks)?;
        // SAFETY: frees snapshot.
        unsafe { sift_ks_dir_free(snap.snap) };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_string`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_string(
    ks_ptr: *mut c_void,
    code: u32,
    len_out: *mut u32,
    str_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ks_ptr` is a valid `RsKeyStore`.
        let ks = unsafe { &mut *ks_ptr.cast::<RsKeyStore>() };
        let mut len = 0u32;
        let s = get_string(ks, code, &mut len)?;
        // SAFETY: output pointers are valid.
        unsafe {
            *len_out = len;
            *str_out = s;
        }
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_find_code`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_find_code(
    ks_ptr: *mut c_void,
    s: *const c_char,
    len: u32,
    code_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ks_ptr` is a valid `RsKeyStore`.
        let ks = unsafe { &mut *ks_ptr.cast::<RsKeyStore>() };
        if !ks.has_runs {
            let snap = refresh_view(ks)?;
            // SAFETY: frees snapshot.
            unsafe { sift_ks_dir_free(snap.snap) };
        }
        let nruns = ks.runs.len();
        let mut found = -1i64;
        for i in (0..nruns).rev() {
            let e = ks.runs[i];
            let d = load_run(ks, &e)?;
            // SAFETY: `d` is valid.
            let code = unsafe { sift_cdict_find_ordered(d, s, len) };
            if code >= 0 {
                found = (e.sum_dl + code as u64) as i64;
                break;
            }
        }
        // SAFETY: `code_out` is writable.
        unsafe { *code_out = found };
        Ok(())
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_word_codes`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_ks_word_codes(
    ks_ptr: *mut c_void,
    words: *const i64,
    nwords: u32,
    out_ptr: *mut *mut i64,
    nout_ptr: *mut u32,
    cap_ptr: *mut u32,
    all_matched_out: *mut bool,
    limit: u32,
    room_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ks_ptr` is a valid `RsKeyStore`.
        let ks = unsafe { &mut *ks_ptr.cast::<RsKeyStore>() };
        let nw = nwords as usize;
        // SAFETY: `words` holds `nwords` entries.
        let word_slice = unsafe { opt_slice(words, nw) };
        let mut matched = vec![false; nw];
        let mut hits = 0u32;
        // SAFETY: queries `sift_test_member_hash_bits` (0 in non-testing builds).
        let bits = unsafe { sift_ks_member_hash_bits() };
        let mut room = true;
        // SAFETY: increments backend visit counter.
        unsafe { sift_ks_visit(KS_VISIT_WORD_CODES) };
        if !ks.has_runs {
            let snap = refresh_view(ks)?;
            // SAFETY: frees snapshot.
            unsafe { sift_ks_dir_free(snap.snap) };
        }
        let nruns = ks.runs.len();
        for i in 0..nruns {
            if !room || nw == 0 {
                break;
            }
            let e = ks.runs[i];
            let d = load_run(ks, &e)?;
            let mut info = CDictInfo {
                mcxt: ptr::null_mut(),
                n: 0,
                stored_order: false,
                nbytes: 0,
            };
            // SAFETY: reads `d->mcxt` and `d->n`.
            unsafe { sift_ks_cdict_info(d, &mut info) };
            let cap_slots = word_slot_capacity(info.n);
            let bytes = cap_slots * size_of::<u32>();

            let pinned = ks.pinned_words();
            let (mut slots, cached_bits) = pinned.unwrap_or((ptr::null_mut(), 0));
            let mut kept_in_pin = pinned.is_some() && !slots.is_null() && cached_bits == bits;
            let dict_hash = |c: u32| -> u64 {
                let mut slen = 0u32;
                // SAFETY: `d` is valid and `c < info.n`.
                unsafe {
                    let s = sift_cdict_str(d, c, &mut slen);
                    sift_member_hash_bytes(s, slen)
                }
            };
            if !kept_in_pin {
                // SAFETY: checks backend cache room.
                let keep = pinned.is_some() && (!slots.is_null() || sift_cache_room(bytes));
                if !slots.is_null() {
                    // SAFETY: zeroes existing table of `cap_slots` u32s.
                    unsafe { opt_slice_mut(slots, cap_slots).fill(0) };
                } else {
                    let target_cx = if keep { info.mcxt } else { ptr::null_mut() };
                    // SAFETY: allocates open-addressed slot array in PG context.
                    slots = unsafe { pg_alloc(target_cx, bytes, true) }?.cast::<u32>();
                }
                // SAFETY: `slots` holds `cap_slots` writable u32s.
                build_word_slots(
                    unsafe { opt_slice_mut(slots, cap_slots) },
                    info.n,
                    dict_hash,
                );
                if keep {
                    // SAFETY: resyncs cache budget and commits.
                    if unsafe { sift_ks_cache_resync_commit(info.mcxt) } {
                        ks.set_pinned_words(slots, bits);
                        kept_in_pin = true;
                    } else {
                        ks.set_pinned_words(ptr::null_mut(), 0);
                    }
                }
            }

            // SAFETY: `slots` holds `cap_slots` readable u32s.
            let slots_sl = unsafe { opt_slice(slots, cap_slots) };
            let probe_res = probe_word_slots(
                slots_sl,
                e.sum_dl,
                word_slice,
                &mut matched,
                &mut hits,
                dict_hash,
                |global_code| -> Result<bool, sift_host::SiftError> {
                    // SAFETY: output counters and buffer pointers are valid.
                    unsafe {
                        let nout = *nout_ptr;
                        if nout >= limit {
                            return Ok(false);
                        }
                        let cap = *cap_ptr;
                        if nout == cap {
                            let new_cap = cap * 2;
                            let mut new_buf: *mut c_void = ptr::null_mut();
                            host_try(|eb| {
                                sift_ks_repalloc_try(
                                    (*out_ptr).cast::<c_void>(),
                                    (new_cap as usize) * size_of::<i64>(),
                                    &mut new_buf,
                                    eb,
                                )
                            })?;
                            *out_ptr = new_buf.cast::<i64>();
                            *cap_ptr = new_cap;
                        }
                        *(*out_ptr).add(nout as usize) = global_code;
                        *nout_ptr = nout + 1;
                    }
                    Ok(true)
                },
            );
            if !kept_in_pin {
                // SAFETY: frees temporary uncached `slots`.
                unsafe { pg_free(slots.cast::<c_void>()) };
            }
            if !probe_res? {
                room = false;
            }
        }
        // SAFETY: output pointers are valid.
        unsafe {
            *all_matched_out = hits == nwords;
            *room_out = room;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ks_run_cache_bytes(
    cdict_struct_bytes: usize,
    n_codes: u32,
    str_bytes: u32,
) -> usize {
    sift_keystore::run_ops::run_cache_estimate_bytes(cdict_struct_bytes, n_codes, str_bytes)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ks_is_store_rel(
    relkind: core::ffi::c_char,
    relam: u32,
    ks_am: u32,
) -> bool {
    sift_keystore::run_ops::is_keystore_rel(relkind as u8, relam, ks_am)
}

/// # Safety
/// `cand` and `cur_name` must be valid NUL-terminated C strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_name_matches(
    was_nsp: u32,
    target_nsp: u32,
    cand: *const core::ffi::c_char,
    cur_name: *const core::ffi::c_char,
) -> bool {
    if cand.is_null() || cur_name.is_null() {
        return false;
    }
    // SAFETY: caller passes valid NUL-terminated C strings.
    let (a, b) = unsafe {
        (
            core::ffi::CStr::from_ptr(cand).to_str().unwrap_or(""),
            core::ffi::CStr::from_ptr(cur_name).to_str().unwrap_or(""),
        )
    };
    sift_keystore::run_ops::store_name_already_matches(was_nsp, target_nsp, a, b)
}
