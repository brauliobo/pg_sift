//! Live C-ABI cutover for `src/col/keystore/run.c` intern/write/merge paths,
//! backed by `sift-keystore`.

use crate::guard::host_try;
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_keystore::{
    SIFT_KEYSTORE_FORMAT_MINOR, SIFT_KEYSTORE_MAX_CODES, SIFT_KEYSTORE_META_FLAG, VRUN_MAX_BYTES,
    VRUN_MERGE_ABOVE, VRUN_MERGE_WIDTH, VRunHead,
};

use crate::ffi_guard;
use crate::r3_f1_ct_ffi::ks_run::{
    CDictInfo, CDirSnapView, VRUN_HEAD_SIZE, dir_runs, get_string, is_uninitialized, load_run,
    refresh_view, rel_name, sift_cdict_find_ordered, sift_cdict_str, sift_ks_cdict_info,
    sift_ks_dir_free, sift_ks_mcxt_delete, sift_ks_visit,
};
use crate::r3_f1_ct_ffi::ks_view::{KS_VISIT_MERGE_CURRENT, KS_VISIT_MERGE_RUNS, RsKeyStore};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry, SIFT_MAX_EXTENTS, invariant_err, limit_err};

const SIFT_COL_DICT_MAX_ENTRY: i64 = 255;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDirEditArg {
    neu: CSiftSegEntry,
    old: [u64; VRUN_MERGE_WIDTH],
    nold: i32,
}

use crate::r3_core_ffi::errctx_extlock::sift_extension_unlock;

unsafe extern "C" {
    fn sift_ks_finish_layout_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_cdict_create_try(
        name: *const c_char,
        cx_out: *mut *mut HostMemCtx,
        dict_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_cdict_intern_try(
        dict: *mut c_void,
        s: *const c_char,
        len: u32,
        code_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_write_run_try(
        rel: *mut c_void,
        dict: *mut c_void,
        pol: *const c_void,
        vhead_bytes: *const u8,
        bulk: bool,
        lo: u32,
        n: u32,
        old: *const CSiftSegEntry,
        nold: i32,
        format_minor: u8,
        meta_flag: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_lock_extend_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_try_merge_lock_try(
        rel: *mut c_void,
        got_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_ks_unlock_merge_lock(rel: *mut c_void);
    fn sift_ks_test_intern_gate_try(err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_ks_limit_dict_entry(def: i64) -> i64;
    fn sift_ks_limit_codes(def: i64) -> i64;
    fn sift_ks_seg_extents_try(
        rel: *mut c_void,
        e: *const CSiftSegEntry,
        ext_out: *mut CSiftExtent,
        n_out: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
const fn vrun_est_bytes(n: u64, str_bytes: u64) -> u64 {
    (VRUN_HEAD_SIZE as u64) + 32 + str_bytes + n * 8
}

fn write_one_run(
    ks: &mut RsKeyStore,
    src: *const c_void,
    from: u32,
    lo: u32,
    n: u32,
    pol: *const c_void,
    old: &[CSiftSegEntry],
) -> Result<(), sift_host::SiftError> {
    if n == 0 {
        return Err(invariant_err(format!(
            "sift keystore: an empty run at code {lo}"
        )));
    }
    let bulk = is_uninitialized(ks)?;
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut t: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates temporary context and `SiftCDict`.
        unsafe {
            sift_ks_cdict_create_try(c"sift scope key store run".as_ptr(), &mut cx, &mut t, eb)
        }
    })?;
    let res = (|| -> Result<(), sift_host::SiftError> {
        for c in 0..n {
            let mut len = 0u32;
            let s = if !src.is_null() {
                // SAFETY: `src` is a valid `SiftCDict`.
                unsafe { sift_cdict_str(src, from + c, &mut len) }
            } else {
                get_string(ks, from + c, &mut len)?
            };
            let mut dummy = 0u32;
            crate::guard::host_try(|eb2| {
                // SAFETY: interns string into temporary run dict.
                unsafe { sift_ks_cdict_intern_try(t, s, len, &mut dummy, eb2) }
            })?;
        }
        let head = VRunHead::new(0, u64::from(lo), n);
        let mut head_bytes = Vec::with_capacity(VRUN_HEAD_SIZE);
        head.encode(&mut head_bytes);
        // SAFETY: serializes, writes segment stream/header, and publishes dir update under SIFT_HOST_TRY.
        host_try(|eb| unsafe {
            sift_ks_write_run_try(
                ks.rel,
                t,
                pol,
                head_bytes.as_ptr(),
                bulk,
                lo,
                n,
                if old.is_empty() {
                    ptr::null()
                } else {
                    old.as_ptr()
                },
                old.len() as i32,
                SIFT_KEYSTORE_FORMAT_MINOR,
                SIFT_KEYSTORE_META_FLAG,
                eb,
            )
        })
    })();
    // SAFETY: deletes temporary MemoryContext on both Ok and Err paths.
    unsafe { sift_ks_mcxt_delete(cx) };
    res
}

fn write_run(
    ks: &mut RsKeyStore,
    src: *const c_void,
    from: u32,
    lo: u32,
    n: u32,
    pol: *const c_void,
    old: &[CSiftSegEntry],
) -> Result<(), sift_host::SiftError> {
    if !old.is_empty() {
        return write_one_run(ks, src, from, lo, n, pol, old);
    }
    let mut pos = 0u32;
    while pos < n {
        let mut cnt = 0u32;
        let mut str_bytes = 0u64;
        while pos + cnt < n {
            let mut len = 0u32;
            if !src.is_null() {
                // SAFETY: `src` is a valid `SiftCDict`.
                let _ = unsafe { sift_cdict_str(src, from + pos + cnt, &mut len) };
            } else {
                let _ = get_string(ks, from + pos + cnt, &mut len)?;
            }
            if cnt > 0
                && vrun_est_bytes(u64::from(cnt) + 1, str_bytes + u64::from(len)) > VRUN_MAX_BYTES
            {
                break;
            }
            str_bytes += u64::from(len);
            cnt += 1;
        }
        write_one_run(ks, src, from + pos, lo + pos, cnt, pol, &[])?;
        pos += cnt;
    }
    Ok(())
}

fn merge_runs(
    ks: &mut RsKeyStore,
    pol: *const c_void,
    snap: &CDirSnapView,
) -> Result<bool, sift_host::SiftError> {
    // SAFETY: `snap.segs` holds `snap.nsegs` entries.
    let segs = unsafe { opt_slice(snap.segs, snap.nsegs.max(0) as usize) };
    let runs = dir_runs(ks.rel, segs, ks.epoch)?;
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(KS_VISIT_MERGE_RUNS) };
    let n = runs.len();
    if n <= VRUN_MERGE_ABOVE {
        return Ok(false);
    }
    for width in (2..=VRUN_MERGE_WIDTH).rev() {
        if width > n {
            continue;
        }
        let mut best: Option<(usize, u64, u32)> = None;
        for i in 0..=n - width {
            let bytes: u64 = runs[i..i + width].iter().map(|r| r.bytes).sum();
            if bytes > VRUN_MAX_BYTES || best.is_some_and(|(_, bb, _)| bytes >= bb) {
                continue;
            }
            let lo = runs[i].sum_dl;
            let total_n = runs[i + width - 1].sum_dl + runs[i + width - 1].ndocs - lo;
            let mut raw = 0u64;
            for r in &runs[i..i + width] {
                let d = load_run(ks, r)?;
                let mut info = CDictInfo {
                    mcxt: ptr::null_mut(),
                    n: 0,
                    stored_order: false,
                    nbytes: 0,
                };
                // SAFETY: reads `d->nbytes`.
                unsafe { sift_ks_cdict_info(d, &mut info) };
                raw += info.nbytes as u64;
            }
            if vrun_est_bytes(total_n, raw) > VRUN_MAX_BYTES {
                continue;
            }
            best = Some((i, bytes, total_n as u32));
        }
        if let Some((best_i, _, best_n)) = best {
            let lo = runs[best_i].sum_dl as u32;
            write_run(
                ks,
                ptr::null(),
                lo,
                lo,
                best_n,
                pol,
                &runs[best_i..best_i + width],
            )?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn merge_when_idle(ks: &mut RsKeyStore, pol: *const c_void) -> Result<(), sift_host::SiftError> {
    let mut got = false;
    crate::guard::host_try(|eb| {
        // SAFETY: conditional page lock under SIFT_HOST_TRY.
        unsafe { sift_ks_try_merge_lock_try(ks.rel, &mut got, eb) }
    })?;
    if !got {
        let snap = refresh_view(ks)?;
        // SAFETY: frees directory snapshot.
        unsafe { sift_ks_dir_free(snap.snap) };
        return Ok(());
    }
    let res = (|| -> Result<(), sift_host::SiftError> {
        crate::guard::host_try(|eb2| {
            // SAFETY: invokes testing gate under SIFT_HOST_TRY.
            unsafe { sift_ks_test_intern_gate_try(eb2) }
        })?;
        let snap = refresh_view(ks)?;
        let merged = merge_runs(ks, pol, &snap);
        // SAFETY: always frees directory snapshot.
        unsafe { sift_ks_dir_free(snap.snap) };
        if merged? {
            let snap2 = refresh_view(ks)?;
            // SAFETY: frees refreshed snapshot.
            unsafe { sift_ks_dir_free(snap2.snap) };
        }
        Ok(())
    })();
    // SAFETY: always releases merge page lock.
    unsafe { sift_ks_unlock_merge_lock(ks.rel) };
    res
}

fn map_codes(
    ks: &mut RsKeyStore,
    batch: *const c_void,
    batch_n: u32,
    map: &mut [u32],
) -> Result<u32, sift_host::SiftError> {
    let mut missing = map.iter().filter(|&&c| c == u32::MAX).count() as u32;
    let nruns = ks.runs.len();
    for r in (0..nruns).rev() {
        if missing == 0 {
            break;
        }
        let e = ks.runs[r];
        let d = load_run(ks, &e)?;
        for (i, slot) in map.iter_mut().enumerate().take(batch_n as usize) {
            if *slot != u32::MAX {
                continue;
            }
            let mut len = 0u32;
            // SAFETY: `batch` is a valid `SiftCDict` with `batch_n` entries.
            let s = unsafe { sift_cdict_str(batch, i as u32, &mut len) };
            // SAFETY: `d` is a valid loaded `SiftCDict`.
            let code = unsafe { sift_cdict_find_ordered(d, s, len) };
            if code >= 0 {
                *slot = (e.sum_dl + code as u64) as u32;
                missing -= 1;
            }
        }
    }
    Ok(missing)
}

fn append_missing(
    ks: &mut RsKeyStore,
    batch: *const c_void,
    batch_n: u32,
    pol: *const c_void,
    map: &mut [u32],
) -> Result<u32, sift_host::SiftError> {
    let mut batch_cx: *mut HostMemCtx = ptr::null_mut();
    let mut fresh: *mut c_void = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates temporary context and `SiftCDict`.
        unsafe {
            sift_ks_cdict_create_try(
                c"sift cache scope key batch".as_ptr(),
                &mut batch_cx,
                &mut fresh,
                eb,
            )
        }
    })?;
    let lo = ks.total as u32;
    let res = (|| -> Result<u32, sift_host::SiftError> {
        // SAFETY: reads `dict_entry` limit.
        let max_entry = unsafe { sift_ks_limit_dict_entry(SIFT_COL_DICT_MAX_ENTRY) };
        for (i, slot) in map.iter_mut().enumerate().take(batch_n as usize) {
            if *slot != u32::MAX {
                continue;
            }
            let mut len = 0u32;
            // SAFETY: `batch` is a valid `SiftCDict`.
            let s = unsafe { sift_cdict_str(batch, i as u32, &mut len) };
            if i64::from(len) > max_entry {
                return Err(limit_err(
                    format!(
                        "a scope key of {len} bytes is longer than the {} bytes a scope key store holds",
                        max_entry as i32
                    ),
                    "",
                    "Use a shorter key, or a key column of an integer type.",
                ));
            }
            let mut code = 0u32;
            crate::guard::host_try(|eb2| {
                // SAFETY: interns key into `fresh`.
                unsafe { sift_ks_cdict_intern_try(fresh, s, len, &mut code, eb2) }
            })?;
            *slot = lo + code;
        }
        let mut finfo = CDictInfo {
            mcxt: ptr::null_mut(),
            n: 0,
            stored_order: false,
            nbytes: 0,
        };
        // SAFETY: reads `fresh->n`.
        unsafe { sift_ks_cdict_info(fresh, &mut finfo) };
        // SAFETY: reads `key_store_codes` limit.
        let max_codes = unsafe { sift_ks_limit_codes(SIFT_KEYSTORE_MAX_CODES as i64) } as u64;
        if u64::from(lo) + u64::from(finfo.n) > max_codes {
            return Err(limit_err(
                format!(
                    "scope key store \"{}\" cannot hold more than {max_codes} keys",
                    rel_name(ks.rel)
                ),
                format!("It has {lo} and the batch needs {} more.", finfo.n),
                "",
            ));
        }
        let n = finfo.n;
        write_run(ks, fresh, 0, lo, n, pol, &[])?;
        Ok(n)
    })();
    // SAFETY: deletes temporary context on both Ok and Err paths.
    unsafe { sift_ks_mcxt_delete(batch_cx) };
    res
}

/// Directory edit callback for `sift_ks_write_run_try`: removes `ed.old` and appends `ed.neu`.
///
/// # Safety
/// `segs`, `nsegs_io`, `next_gen_io`, and `ed_ptr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_dir_edit_apply(
    segs: *mut CSiftSegEntry,
    nsegs_io: *mut i32,
    next_gen_io: *mut u64,
    ed_ptr: *const c_void,
) {
    // SAFETY: caller passes valid directory buffer and `CDirEditArg`.
    unsafe {
        let ed = &*ed_ptr.cast::<CDirEditArg>();
        let nsegs = *nsegs_io as usize;
        let mut k = 0usize;
        for i in 0..nsegs {
            let entry = *segs.add(i);
            let mut gone = false;
            for j in 0..(ed.nold as usize) {
                if entry.generation == ed.old[j] {
                    gone = true;
                }
            }
            if !gone {
                *segs.add(k) = entry;
                k += 1;
            }
        }
        *segs.add(k) = ed.neu;
        *nsegs_io = (k + 1) as i32;
        if *next_gen_io < ed.neu.generation + 1 {
            *next_gen_io = ed.neu.generation + 1;
        }
    }
}

/// Checks whether all `old` generations are still present in `segs[0..nsegs]` (`merge_current`).
///
/// # Safety
/// `segs` is readable for `nsegs`, `old` is readable for `nold`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_merge_current_check(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    old: *const u64,
    nold: i32,
) -> bool {
    // SAFETY: increments backend visit counter.
    unsafe { sift_ks_visit(KS_VISIT_MERGE_CURRENT) };
    if nold <= 0 {
        return true;
    }
    if segs.is_null() || nsegs <= 0 || old.is_null() {
        return false;
    }
    // SAFETY: caller passes valid slices.
    let seg_slice = unsafe { slice::from_raw_parts(segs, nsegs as usize) };
    // SAFETY: caller passes valid slices.
    let old_slice = unsafe { slice::from_raw_parts(old, nold as usize) };
    let mut found = 0usize;
    for s in seg_slice {
        for &g in old_slice {
            if s.generation == g {
                found += 1;
            }
        }
    }
    found == old_slice.len()
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_keystore_intern`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_intern(
    ks_ptr: *mut c_void,
    batch: *const c_void,
    pol: *const c_void,
    map_ptr: *mut u32,
    appended_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `ks_ptr` is a valid `RsKeyStore`.
        let ks = unsafe { &mut *ks_ptr.cast::<RsKeyStore>() };
        let mut binfo = CDictInfo {
            mcxt: ptr::null_mut(),
            n: 0,
            stored_order: false,
            nbytes: 0,
        };
        // SAFETY: reads `batch->n`.
        unsafe { sift_ks_cdict_info(batch, &mut binfo) };
        if binfo.n == 0 {
            if is_uninitialized(ks)? {
                crate::guard::host_try(|eb| {
                    // SAFETY: initializes keystore layout under SIFT_HOST_TRY.
                    unsafe { sift_ks_finish_layout_try(ks.rel, eb) }
                })?;
            }
            // SAFETY: `appended_out` is writable.
            unsafe { *appended_out = 0 };
            return Ok(());
        }
        // SAFETY: `map_ptr` holds `binfo.n` writable u32s.
        let map = unsafe { slice::from_raw_parts_mut(map_ptr, binfo.n as usize) };
        map.fill(u32::MAX);
        let snap = refresh_view(ks)?;
        // SAFETY: frees snapshot.
        unsafe { sift_ks_dir_free(snap.snap) };
        let total = ks.total;
        let mut missing = map_codes(ks, batch, binfo.n, map)?;
        if missing == 0 {
            // SAFETY: `appended_out` is writable.
            unsafe { *appended_out = 0 };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: acquires relation extension lock under SIFT_HOST_TRY.
            unsafe { sift_ks_lock_extend_try(ks.rel, eb) }
        })?;
        let appended_res = (|| -> Result<u32, sift_host::SiftError> {
            let snap2 = refresh_view(ks)?;
            // SAFETY: frees snapshot.
            unsafe { sift_ks_dir_free(snap2.snap) };
            if ks.total != total {
                missing = map_codes(ks, batch, binfo.n, map)?;
            }
            if missing > 0 {
                append_missing(ks, batch, binfo.n, pol, map)
            } else {
                Ok(0)
            }
        })();
        // SAFETY: always releases extension lock.
        unsafe { sift_extension_unlock(ks.rel) };
        let appended = appended_res?;
        if appended > 0 {
            merge_when_idle(ks, pol)?;
        }
        // SAFETY: `appended_out` is writable.
        unsafe { *appended_out = appended };
        Ok(())
    })
}

/// Helper to collect extents of `old[0..nold]` for `sift_ks_write_run_try`.
///
/// # Safety
/// `old` is readable for `nold`; `ext_out` has room for `nold * (SIFT_MAX_EXTENTS + 1)`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ks_collect_old_extents(
    rel: *mut c_void,
    old: *const CSiftSegEntry,
    nold: c_int,
    ext_out: *mut CSiftExtent,
    nrel_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nrel = 0i32;
        if nold > 0 && !old.is_null() {
            // SAFETY: `old` holds `nold` entries.
            let slice = unsafe { slice::from_raw_parts(old, nold as usize) };
            let mut tmp = [CSiftExtent::default(); SIFT_MAX_EXTENTS];
            for e in slice {
                let mut k = 0i32;
                // SAFETY: reads extents of `e` under SIFT_HOST_TRY.
                host_try(|eb| unsafe {
                    sift_ks_seg_extents_try(rel, e, tmp.as_mut_ptr(), &mut k, eb)
                })?;
                for item in tmp.iter().take(k as usize) {
                    // SAFETY: `ext_out` has room for `nold * (SIFT_MAX_EXTENTS + 1)`.
                    unsafe { *ext_out.add(nrel as usize) = *item };
                    nrel += 1;
                }
                let hdr = e.header_blk;
                if nrel > 0 {
                    // SAFETY: `nrel - 1 >= 0`.
                    let prev = unsafe { &mut *ext_out.add((nrel - 1) as usize) };
                    if prev.start + prev.nblocks == hdr {
                        prev.nblocks += 1;
                        continue;
                    }
                }
                // SAFETY: `ext_out` has room.
                unsafe {
                    *ext_out.add(nrel as usize) = CSiftExtent {
                        start: hdr,
                        nblocks: 1,
                    };
                }
                nrel += 1;
            }
        }
        // SAFETY: `nrel_out` is writable.
        unsafe { *nrel_out = nrel };
        Ok(())
    })
}
