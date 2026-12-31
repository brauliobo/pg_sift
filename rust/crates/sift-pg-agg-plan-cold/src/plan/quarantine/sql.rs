use crate::plan::quarantine::orch::{sift_quar_publish, sift_quar_reap};
use crate::plan::quarantine::pg_entry::{
    quar_host_db_exists, quar_host_file_current, quar_host_has_top_xid, quar_host_spill_live, quar_table,
    sift_quar_entries,
};
use core::sync::atomic::Ordering;
use sift_pg_core::sys::runtime::quarantine::{CQuarEntry, QuarKey, QuarShm, with_quar_local};
use sift_quarantine::orch::should_retry_rows_after_reap;
use sift_quarantine::shm::collect_rows_slices;
use sift_quarantine::table::QuarTable;
use sift_quarantine::{QUAR_ENTRIES, QUAR_SPILL};
pub(crate) fn quar_collect_and_reap(my_db: u32) -> Result<Vec<CQuarEntry>, sift_host::SiftError> {
    sift_quar_publish()?;
    let table = quar_table()?;
    let mut copy = vec![CQuarEntry::default(); QUAR_ENTRIES];
    let mut foreign = vec![CQuarEntry::default(); QUAR_ENTRIES];
    let mut spill = [QuarKey::default(); QUAR_SPILL];
    let collect_once = |copy: &mut [CQuarEntry], foreign: &mut [CQuarEntry], spill: &mut [QuarKey; QUAR_SPILL]| {
        let shared = table.map(QuarShm::read);
        let entries = shared.as_deref().map(|table| table.entries(sift_quar_entries()));
        let spilled = shared.as_deref().map(QuarTable::spilled);
        with_quar_local(|local| {
            let local = shared.is_none().then_some(local);
            collect_rows_slices(entries, spilled, local, my_db, copy, Some(foreign), Some(spill))
        })
    };
    let reap_once = |copy_sl: &mut [CQuarEntry],
                     n: usize,
                     nf: usize,
                     foreign_v: &[CQuarEntry],
                     ns: usize,
                     spill_a: &[QuarKey; QUAR_SPILL]|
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
            sift_quar_reap(&gone)?;
            reaped = true;
        }
        Ok((live, reaped))
    };
    let (n, nf, ns) = collect_once(&mut copy, &mut foreign, &mut spill);
    let (mut live, reaped) = reap_once(&mut copy, n, nf, &foreign, ns, &spill)?;
    let overflowed = table.map_or(0, |table| table.counters.overflowed.load(Ordering::Relaxed));
    if should_retry_rows_after_reap(table.is_some(), reaped, quar_host_has_top_xid(), overflowed) {
        sift_quar_publish()?;
        let (n2, nf2, ns2) = collect_once(&mut copy, &mut foreign, &mut spill);
        let (live2, _) = reap_once(&mut copy, n2, nf2, &foreign, ns2, &spill)?;
        live = live2;
    }
    copy.truncate(live);
    Ok(copy)
}
