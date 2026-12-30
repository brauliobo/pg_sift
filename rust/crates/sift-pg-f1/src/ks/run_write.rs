use crate::common::{host_out, invariant_err, limit_err};
use crate::consts::{SIFT_COL_DICT_MAX_ENTRY, SIFT_MAX_EXTENTS};
use crate::guard::opt_slice;
use crate::ks::run::{
    CDictInfo, CDirSnapView, VRUN_HEAD_SIZE, dir_runs, get_string, is_uninitialized, load_run,
    refresh_view, rel_name, sift_cdict_find_ordered, sift_cdict_str, sift_ks_cdict_info,
    sift_ks_dir_free, sift_ks_mcxt_delete, sift_ks_visit,
};
use crate::ks::view::{KS_VISIT_MERGE_CURRENT, KS_VISIT_MERGE_RUNS, RsKeyStore};
use crate::store::types::{CSiftExtent, CSiftSegEntry};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_keystore::{
    SIFT_KEYSTORE_FORMAT_MINOR, SIFT_KEYSTORE_MAX_CODES, SIFT_KEYSTORE_META_FLAG, VRUN_MAX_BYTES,
    VRUN_MERGE_ABOVE, VRUN_MERGE_WIDTH, VRunHead,
};
use sift_pg_base::host_result;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CDirEditArg {
    neu: CSiftSegEntry,
    old: [u64; VRUN_MERGE_WIDTH],
    nold: i32,
}
use crate::col::ks::{
    SiftKsWriteRunTryArgs, sift_ks_cdict_create_try, sift_ks_cdict_intern_try,
    sift_ks_finish_layout_try, sift_ks_limit_codes, sift_ks_limit_dict_entry,
    sift_ks_lock_extend_try, sift_ks_seg_extents_try, sift_ks_test_intern_gate_try,
    sift_ks_try_merge_lock_try, sift_ks_unlock_merge_lock, sift_ks_write_run_try,
};
use crate::host::sift_extension_unlock;
#[inline]
const fn vrun_est_bytes(n: u64, str_bytes: u64) -> u64 {
    (VRUN_HEAD_SIZE as u64) + 32 + str_bytes + n * 8
}
fn write_one_run(
    ks: &mut RsKeyStore,
    src: *const u8,
    from: u32,
    lo: u32,
    n: u32,
    pol: *const c_void,
    old: &[CSiftSegEntry],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if n == 0 {
            return Err(invariant_err(format!(
                "sift keystore: an empty run at code {lo}"
            )));
        }
        let bulk = is_uninitialized(ks)?;
        let mut cx = ptr::null_mut();
        let t: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            sift_ks_cdict_create_try(c"sift scope key store run".as_ptr(), &mut cx, output, err)
        })?
        .cast();
        let res = (|| -> Result<(), sift_host::SiftError> {
            for c in 0..n {
                let mut len = 0u32;
                let s = if !src.is_null() {
                    sift_cdict_str(src.cast(), from + c, &mut len)
                } else {
                    get_string(ks, from + c, &mut len)?
                };
                host_out(0u32, |output, err| {
                    sift_ks_cdict_intern_try(t.cast(), s, len, output, err)
                })?;
            }
            let head = VRunHead::new(0, u64::from(lo), n);
            let mut head_bytes = Vec::with_capacity(VRUN_HEAD_SIZE);
            head.encode(&mut head_bytes);
            sift_pg_base::guard::call_host(|__err| {
                sift_ks_write_run_try(SiftKsWriteRunTryArgs {
                    rel: ks.rel,
                    dict: t,
                    pol,
                    vhead_bytes: head_bytes.as_ptr(),
                    bulk,
                    lo,
                    n,
                    old: if old.is_empty() {
                        ptr::null()
                    } else {
                        old.as_ptr()
                    },
                    nold: old.len() as i32,
                    format_minor: SIFT_KEYSTORE_FORMAT_MINOR,
                    meta_flag: SIFT_KEYSTORE_META_FLAG,
                    err: __err,
                })
            })
        })();
        sift_ks_mcxt_delete(cx);
        res
    }
}
fn write_run(
    ks: &mut RsKeyStore,
    src: *const u8,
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
    loop {
        if pos >= n {
            break;
        }
        let (mut cnt, mut str_bytes) = (0u32, 0u64);
        for k in pos..n {
            let mut len = 0u32;
            if !src.is_null() {
                let _ = unsafe { sift_cdict_str(src.cast(), from + k, &mut len) };
            } else {
                let _ = get_string(ks, from + k, &mut len)?;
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
    unsafe {
        let segs = opt_slice(snap.segs, snap.nsegs.max(0) as usize);
        let runs = dir_runs(ks.rel, segs, ks.epoch)?;
        sift_ks_visit(KS_VISIT_MERGE_RUNS);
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
                    sift_ks_cdict_info(d.cast(), &mut info);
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
}
fn merge_when_idle(ks: &mut RsKeyStore, pol: *const c_void) -> Result<(), sift_host::SiftError> {
    unsafe {
        let got = host_out(false, |output, err| {
            sift_ks_try_merge_lock_try(ks.rel, output, err)
        })?;
        if !got {
            let snap = refresh_view(ks)?;
            sift_ks_dir_free(snap.snap);
            return Ok(());
        }
        let res = (|| -> Result<(), sift_host::SiftError> {
            host_result!(sift_ks_test_intern_gate_try())?;
            let snap = refresh_view(ks)?;
            let merged = merge_runs(ks, pol, &snap);
            sift_ks_dir_free(snap.snap);
            if merged? {
                let snap2 = refresh_view(ks)?;
                sift_ks_dir_free(snap2.snap);
            }
            Ok(())
        })();
        sift_ks_unlock_merge_lock(ks.rel);
        res
    }
}
fn map_codes(
    ks: &mut RsKeyStore,
    batch: *const c_void,
    batch_n: u32,
    map: &mut [u32],
) -> Result<u32, sift_host::SiftError> {
    unsafe {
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
                let s = sift_cdict_str(batch.cast(), i as u32, &mut len);
                let code = sift_cdict_find_ordered(d, s, len);
                if code >= 0 {
                    *slot = (e.sum_dl + code as u64) as u32;
                    missing -= 1;
                }
            }
        }
        Ok(missing)
    }
}
fn append_missing(
    ks: &mut RsKeyStore,
    batch: *const c_void,
    batch_n: u32,
    pol: *const c_void,
    map: &mut [u32],
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let mut batch_cx = ptr::null_mut();
        let fresh: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            sift_ks_cdict_create_try(
                c"sift cache scope key batch".as_ptr(),
                &mut batch_cx,
                output,
                err,
            )
        })?
        .cast();
        let lo = ks.total as u32;
        let res = (|| -> Result<u32, sift_host::SiftError> {
            let max_entry = sift_ks_limit_dict_entry(SIFT_COL_DICT_MAX_ENTRY as i64);
            for (i, slot) in map.iter_mut().enumerate().take(batch_n as usize) {
                if *slot != u32::MAX {
                    continue;
                }
                let mut len = 0u32;
                let s = sift_cdict_str(batch.cast(), i as u32, &mut len);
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
                let code = host_out(0u32, |output, err| {
                    sift_ks_cdict_intern_try(fresh.cast(), s, len, output, err)
                })?;
                *slot = lo + code;
            }
            let mut finfo = CDictInfo {
                mcxt: ptr::null_mut(),
                n: 0,
                stored_order: false,
                nbytes: 0,
            };
            sift_ks_cdict_info(fresh.cast(), &mut finfo);
            let max_codes = sift_ks_limit_codes(SIFT_KEYSTORE_MAX_CODES as i64) as u64;
            if u64::from(lo) + u64::from(finfo.n) > max_codes {
                return Err(sift_host::SiftError::limit_with_detail(
                    format!(
                        "scope key store \"{}\" cannot hold more than {max_codes} keys",
                        rel_name(ks.rel)
                    ),
                    format!("It has {lo} and the batch needs {} more.", finfo.n),
                ));
            }
            let n = finfo.n;
            write_run(ks, fresh.cast(), 0, lo, n, pol, &[])?;
            Ok(n)
        })();
        sift_ks_mcxt_delete(batch_cx);
        res
    }
}
pub unsafe extern "C" fn sift_rs_ks_dir_edit_apply(
    segs: *mut CSiftSegEntry,
    nsegs_io: *mut i32,
    next_gen_io: *mut u64,
    ed_ptr: *const c_void,
) {
    unsafe {
        let ed = &*ed_ptr.cast::<CDirEditArg>();
        let (nsegs, mut k) = (*nsegs_io as usize, 0usize);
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
pub unsafe fn sift_rs_ks_merge_current_check(
    segs: *const CSiftSegEntry,
    nsegs: i32,
    old: *const u64,
    nold: i32,
) -> bool {
    unsafe {
        sift_ks_visit(KS_VISIT_MERGE_CURRENT);
        if nold <= 0 {
            return true;
        }
        if segs.is_null() || nsegs <= 0 || old.is_null() {
            return false;
        }
        let (seg_slice, old_slice) = (
            crate::guard::opt_slice(segs, nsegs.max(0) as usize),
            crate::guard::opt_slice(old, nold.max(0) as usize),
        );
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
}
pub unsafe fn sift_rs_ks_intern(
    ks_ptr: *mut c_void,
    batch: *const c_void,
    pol: *const c_void,
    map_ptr: *mut u32,
    appended_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ks = &mut *ks_ptr.cast::<RsKeyStore>();
        let mut binfo = CDictInfo {
            mcxt: ptr::null_mut(),
            n: 0,
            stored_order: false,
            nbytes: 0,
        };
        sift_ks_cdict_info(batch.cast(), &mut binfo);
        if binfo.n == 0 {
            if is_uninitialized(ks)? {
                sift_ks_finish_layout_try(ks.rel)?;
            }
            *appended_out = 0;
            return Ok(());
        }
        let map = crate::guard::opt_slice_mut(map_ptr, binfo.n as usize);
        map.fill(u32::MAX);
        let snap = refresh_view(ks)?;
        sift_ks_dir_free(snap.snap);
        let total = ks.total;
        let mut missing = map_codes(ks, batch, binfo.n, map)?;
        if missing == 0 {
            *appended_out = 0;
            return Ok(());
        }
        host_result!(sift_ks_lock_extend_try(ks.rel))?;
        let appended_res = (|| -> Result<u32, sift_host::SiftError> {
            let snap2 = refresh_view(ks)?;
            sift_ks_dir_free(snap2.snap);
            if ks.total != total {
                missing = map_codes(ks, batch, binfo.n, map)?;
            }
            if missing > 0 {
                append_missing(ks, batch, binfo.n, pol, map)
            } else {
                Ok(0)
            }
        })();
        sift_extension_unlock(ks.rel);
        let appended = appended_res?;
        if appended > 0 {
            merge_when_idle(ks, pol)?;
        }
        *appended_out = appended;
        Ok(())
    }
}
pub unsafe fn sift_rs_ks_collect_old_extents(
    rel: *mut HostRel,
    old: *const CSiftSegEntry,
    nold: c_int,
    ext_out: *mut CSiftExtent,
    nrel_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let mut nrel = 0i32;
            if nold > 0 && !old.is_null() {
                let slice = crate::guard::opt_slice(old, nold.max(0) as usize);
                let mut tmp = [CSiftExtent::default(); SIFT_MAX_EXTENTS];
                for e in slice {
                    let k = host_out(0i32, |output, err| {
                        sift_ks_seg_extents_try(rel, e, tmp.as_mut_ptr().cast(), output, err)
                    })?;
                    for item in tmp.iter().take(k as usize) {
                        *ext_out.add(nrel as usize) = *item;
                        nrel += 1;
                    }
                    let hdr = e.header_blk;
                    if nrel > 0 {
                        let prev = &mut *ext_out.add((nrel - 1) as usize);
                        if prev.start + prev.nblocks == hdr {
                            prev.nblocks += 1;
                            continue;
                        }
                    }
                    *ext_out.add(nrel as usize) = CSiftExtent {
                        start: hdr,
                        nblocks: 1,
                    };
                    nrel += 1;
                }
            }
            *nrel_out = nrel;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
