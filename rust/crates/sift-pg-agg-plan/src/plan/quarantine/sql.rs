use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::quarantine::orch::{
    shm_view_zero, sift_quar_publish, sift_quar_reap, with_shm_lock,
};
use crate::plan::quarantine::pg_entry::{
    quar_host_db_exists_try, quar_host_file_current_try, quar_host_has_top_xid,
    quar_host_spill_live_try, quar_host_view, sift_quar_local, sift_quar_table,
};
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, CQuarKey, CQuarShmView};
use sift_quarantine::orch::should_retry_rows_after_reap;
use sift_quarantine::shm::{audit_active_slice, collect_rows_slices};
use sift_quarantine::{QUAR_ENTRIES, QUAR_LOCAL, QUAR_SPILL};
#[derive(Debug)]
pub struct SiftRsQuarCollectRowsArgs<'a0> {
    pub v: *const CQuarShmView,
    pub local: *const CQuarEntry,
    pub my_db: u32,
    pub copy: *mut CQuarEntry,
    pub foreign: *mut CQuarEntry,
    pub nforeign_out: &'a0 mut c_int,
    pub spill: *mut CQuarKey,
    pub nspill_out: *mut c_int,
}
pub unsafe fn sift_rs_quar_collect_rows(
    SiftRsQuarCollectRowsArgs {
        v,
        local,
        my_db,
        copy,
        foreign,
        nforeign_out,
        spill,
        nspill_out,
    }: SiftRsQuarCollectRowsArgs<'_>,
) -> c_int {
    unsafe {
        let (copy_sl, foreign_sl, shared_entries, shared_spill_vec, local_sl) = {
            let copy_sl = opt_slice_mut(copy, QUAR_ENTRIES);
            let foreign_sl = if foreign.is_null() {
                None
            } else {
                Some(opt_slice_mut(foreign, QUAR_ENTRIES))
            };
            if let Some(view) = v.as_ref() {
                let limit = usize::from(*view.nused)
                    .min(view.max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
                let entries = opt_slice(view.entry, limit);
                let spill_vec = if !spill.is_null() && !nspill_out.is_null() {
                    let ns = ((*view.nspill.cast::<AtomicU32>()).load(Ordering::Relaxed) as usize)
                        .min(QUAR_SPILL);
                    Some(
                        opt_slice(view.spill, ns)
                            .iter()
                            .map(|k| k.to_rs())
                            .collect::<Vec<_>>(),
                    )
                } else {
                    None
                };
                (copy_sl, foreign_sl, Some(entries), spill_vec, None)
            } else if !local.is_null() {
                (
                    copy_sl,
                    foreign_sl,
                    None,
                    None,
                    Some(opt_slice(local, QUAR_LOCAL)),
                )
            } else {
                (copy_sl, foreign_sl, None, None, None)
            }
        };
        let mut spill_tmp = [sift_quarantine::QuarKey::default(); QUAR_SPILL];
        let (n, nforeign, nspill) = collect_rows_slices(
            shared_entries,
            shared_spill_vec.as_deref(),
            local_sl,
            my_db,
            copy_sl,
            foreign_sl,
            if !spill.is_null() && !nspill_out.is_null() {
                Some(&mut spill_tmp)
            } else {
                None
            },
        );
        if nspill > 0 && !spill.is_null() {
            let spill_out = opt_slice_mut(spill, nspill);
            for (dst, &src) in spill_out.iter_mut().zip(spill_tmp[..nspill].iter()) {
                *dst = CQuarKey::from_rs(src);
            }
        }
        *nforeign_out = nforeign as i32;
        sift_pg_base::guard::write_opt(nspill_out, nspill as i32);
        n as i32
    }
}
pub unsafe fn sift_rs_quar_active_audit(
    v: *const CQuarShmView,
    my_db: u32,
    here_out: &mut c_int,
    matches_out: &mut bool,
) {
    unsafe {
        let Some(view) = v.as_ref() else {
            *here_out = 0;
            *matches_out = true;
            return;
        };
        let (entries, atomic_active) = {
            let limit = usize::from(*view.nused)
                .min(view.max_entries.clamp(0, QUAR_ENTRIES as i32) as usize);
            (
                opt_slice(view.entry, limit),
                (*view.active_count.cast::<AtomicU32>()).load(Ordering::Relaxed),
            )
        };
        let summary = audit_active_slice(entries, my_db, atomic_active);
        *here_out = summary.here;
        *matches_out = summary.matches_atomic;
    }
}
pub unsafe fn sift_rs_quar_collect_and_reap(
    my_db: u32,
    copy_out: *mut CQuarEntry,
    live_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_quar_publish(sift_quar_table().cast());
        let q = sift_quar_table();
        let mut foreign = vec![CQuarEntry::default(); QUAR_ENTRIES];
        let mut spill = [CQuarKey::default(); QUAR_SPILL];
        let collect_once = |copy_p: *mut CQuarEntry,
                            foreign_v: &mut [CQuarEntry],
                            spill_a: &mut [CQuarKey; QUAR_SPILL]|
         -> (usize, usize, usize) {
            let (mut nf, mut ns) = (0i32, 0i32);
            let n = if !q.is_null() {
                with_shm_lock(q.cast(), false, |v| {
                    sift_rs_quar_collect_rows(SiftRsQuarCollectRowsArgs {
                        v,
                        local: ptr::null(),
                        my_db,
                        copy: copy_p,
                        foreign: foreign_v.as_mut_ptr(),
                        nforeign_out: &mut nf,
                        spill: spill_a.as_mut_ptr(),
                        nspill_out: &mut ns,
                    })
                })
            } else {
                sift_rs_quar_collect_rows(SiftRsQuarCollectRowsArgs {
                    v: ptr::null(),
                    local: ptr::addr_of!(sift_quar_local).cast(),
                    my_db,
                    copy: copy_p,
                    foreign: foreign_v.as_mut_ptr(),
                    nforeign_out: &mut nf,
                    spill: spill_a.as_mut_ptr(),
                    nspill_out: &mut ns,
                })
            };
            (n.max(0) as usize, nf.max(0) as usize, ns.max(0) as usize)
        };
        let reap_once = |copy_p: *mut CQuarEntry,
                         n: usize,
                         nf: usize,
                         foreign_v: &[CQuarEntry],
                         ns: usize,
                         spill_a: &[CQuarKey; QUAR_SPILL]|
         -> Result<(usize, bool), sift_host::SiftError> {
            let copy_sl = opt_slice_mut(copy_p, n);
            let (mut gone, mut live) = (Vec::new(), 0usize);
            for i in 0..n {
                let ent = copy_sl[i];
                let cur = sift_pg_base::guard::host_out(false, |output, eb| {
                    quar_host_file_current_try(&ent, output, eb)
                })?;
                if cur {
                    copy_sl[live] = ent;
                    live += 1;
                } else {
                    gone.push(ent);
                }
            }
            for f in foreign_v.iter().take(nf) {
                let exists = sift_pg_base::guard::host_out(false, |output, eb| {
                    quar_host_db_exists_try(f.file.db, output, eb)
                })?;
                if !exists {
                    gone.push(*f);
                }
            }
            for k in spill_a.iter().take(ns) {
                let is_live = sift_pg_base::guard::host_out(false, |output, eb| {
                    quar_host_spill_live_try(k, output, eb)
                })?;
                if !is_live {
                    gone.push(CQuarEntry {
                        file: *k,
                        indexoid: 0,
                        ..CQuarEntry::default()
                    });
                }
            }
            let mut reaped = false;
            let has_xid = quar_host_has_top_xid();
            if !gone.is_empty() && !has_xid {
                sift_quar_reap(q.cast(), gone.as_ptr(), gone.len() as i32);
                reaped = true;
            }
            Ok((live, reaped))
        };
        let (n, nf, ns) = collect_once(copy_out, &mut foreign, &mut spill);
        let (mut live, reaped) = reap_once(copy_out, n, nf, &foreign, ns, &spill)?;
        let overflowed = if !q.is_null() {
            let mut v = shm_view_zero();
            quar_host_view(q.cast(), &mut v);
            (*v.overflowed.cast::<AtomicU32>()).load(Ordering::Relaxed)
        } else {
            0
        };
        let has_xid = quar_host_has_top_xid();
        if should_retry_rows_after_reap(!q.is_null(), reaped, has_xid, overflowed) {
            sift_quar_publish(q.cast());
            let (n2, nf2, ns2) = collect_once(copy_out, &mut foreign, &mut spill);
            let (live2, _) = reap_once(copy_out, n2, nf2, &foreign, ns2, &spill)?;
            live = live2;
        }
        if let Some(o) = live_out.as_mut() {
            *o = live as i32;
        }
        Ok(())
    }
}
