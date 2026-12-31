use crate::plan::quarantine::pg_entry::{
    CQuarShm, QuarShmRead, quar_host_db_exists, quar_host_file_current, quar_host_has_top_xid, quar_host_spill_live,
    quar_publish_shm, quar_reap_entries, with_local,
};
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, CQuarKey};
use sift_quarantine::orch::should_retry_rows_after_reap;
#[cfg(feature = "testing")]
use sift_quarantine::shm::audit_active_slice;
use sift_quarantine::shm::collect_rows_slices;
use sift_quarantine::{QUAR_ENTRIES, QUAR_SPILL};
fn collect_rows(
    shared: Option<&QuarShmRead<'_>>,
    local: Option<&[CQuarEntry]>,
    my_db: u32,
    copy_sl: &mut [CQuarEntry],
    foreign_sl: &mut [CQuarEntry],
    spill_out: &mut [CQuarKey; QUAR_SPILL],
) -> (usize, usize, usize) {
    let shared_spill_vec = shared.map(|s| s.spill.iter().map(|k| k.to_rs()).collect::<Vec<_>>());
    let mut spill_tmp = [sift_quarantine::QuarKey::default(); QUAR_SPILL];
    let (n, nforeign, nspill) = collect_rows_slices(
        shared.map(|s| s.entries),
        shared_spill_vec.as_deref(),
        local,
        my_db,
        copy_sl,
        Some(foreign_sl),
        Some(&mut spill_tmp),
    );
    for (dst, &src) in spill_out.iter_mut().zip(spill_tmp[..nspill].iter()) {
        *dst = CQuarKey::from_rs(src);
    }
    (n, nforeign, nspill)
}
#[cfg(feature = "testing")]
pub(crate) fn quar_active_audit(read: &QuarShmRead<'_>, my_db: u32) -> (i32, bool) {
    let summary = audit_active_slice(read.entries, my_db, read.active_count);
    (summary.here, summary.matches_atomic)
}
pub(crate) fn quar_collect_and_reap(my_db: u32) -> Result<Vec<CQuarEntry>, sift_host::SiftError> {
    let q = CQuarShm::table();
    quar_publish_shm(q);
    let mut copy = vec![CQuarEntry::default(); QUAR_ENTRIES];
    let mut foreign = vec![CQuarEntry::default(); QUAR_ENTRIES];
    let mut spill = [CQuarKey::default(); QUAR_SPILL];
    let collect_once =
        |copy_v: &mut [CQuarEntry], foreign_v: &mut [CQuarEntry], spill_a: &mut [CQuarKey; QUAR_SPILL]| {
            if let Some(shm) = q {
                shm.with_lock_read(|read| collect_rows(Some(read), None, my_db, copy_v, foreign_v, spill_a))
            } else {
                with_local(|local| collect_rows(None, Some(local), my_db, copy_v, foreign_v, spill_a))
            }
        };
    let reap_once = |copy_sl: &mut [CQuarEntry],
                     n: usize,
                     nf: usize,
                     foreign_v: &[CQuarEntry],
                     ns: usize,
                     spill_a: &[CQuarKey; QUAR_SPILL]|
     -> Result<(usize, bool), sift_host::SiftError> {
        let (mut gone, mut live) = (Vec::new(), 0usize);
        for i in 0..n {
            let ent = copy_sl[i];
            if quar_host_file_current(&ent)? {
                copy_sl[live] = ent;
                live += 1;
            } else {
                gone.push(ent);
            }
        }
        for f in foreign_v.iter().take(nf) {
            if !quar_host_db_exists(f.file.db)? {
                gone.push(*f);
            }
        }
        for k in spill_a.iter().take(ns) {
            if !quar_host_spill_live(k)? {
                gone.push(CQuarEntry { file: *k, indexoid: 0, ..CQuarEntry::default() });
            }
        }
        let mut reaped = false;
        if !gone.is_empty() && !quar_host_has_top_xid() {
            quar_reap_entries(q, &gone);
            reaped = true;
        }
        Ok((live, reaped))
    };
    let (n, nf, ns) = collect_once(&mut copy, &mut foreign, &mut spill);
    let (mut live, reaped) = reap_once(&mut copy, n, nf, &foreign, ns, &spill)?;
    let overflowed = q.map_or(0, CQuarShm::overflowed);
    if should_retry_rows_after_reap(q.is_some(), reaped, quar_host_has_top_xid(), overflowed) {
        quar_publish_shm(q);
        let (n2, nf2, ns2) = collect_once(&mut copy, &mut foreign, &mut spill);
        let (live2, _) = reap_once(&mut copy, n2, nf2, &foreign, ns2, &spill)?;
        live = live2;
    }
    copy.truncate(live);
    Ok(copy)
}
