use super::sift_r3_host_rel_oid;
pub(crate) use crate::crt::host::runtime::{
    sift_r3_host_call_met, sift_r3_host_meta_reads_get, sift_r3_host_prng_range,
    sift_r3_host_reads_meta_update,
};
use crate::pg::externs::sift_r3_host_recovery_in_progress;
use core::cell::RefCell;
use core::ffi::c_void;
use sift_abi::handles::SiftMetaPageData;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
const SCANS_EXACT: u64 = 64;
const SIFT_META_READS: usize = 3;
const SIFT_READ_WBUF: i32 = 0;
const SIFT_READ_MARKS: i32 = 1;
const SIFT_READ_SCANS: i32 = 2;
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CMetaReads {
    pub gen_id: u64,
    pub paid: u64,
}
#[derive(Clone, Copy, Debug)]
struct Pending {
    index: u32,
    kind: i32,
    gen_id: u64,
    paid: u64,
}
struct ReadsState {
    pending: Vec<Pending>,
    marked_here: bool,
}
sift_pg_base::pg_backend_local! {
    static READS: RefCell<ReadsState> = const {
        RefCell::new(ReadsState {
            pending: Vec::new(),
            marked_here: false,
        })
    };
}
pub type CReadsMetFn = Option<unsafe extern "C" fn(*mut c_void) -> bool>;
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CReadsPendingItem {
    pub kind: i32,
    pub gen_id: u64,
    pub paid: u64,
}
use crate::crt::entry::sift_catalog_write_ok;
fn reads_add_oid(oid: u32, kind: i32, gen_id: u64, paid: u64) {
    if paid == 0 {
        return;
    }
    READS.with(|cell| {
        let mut st = cell.borrow_mut();
        for p in &mut st.pending {
            if p.index == oid && p.kind == kind && p.gen_id == gen_id {
                p.paid = p.paid.wrapping_add(paid);
                return;
            }
        }
        st.pending.push(Pending {
            index: oid,
            kind,
            gen_id,
            paid,
        });
    });
}
fn reads_paid_oid(oid: u32, meta: *const c_void, kind: i32, gen_id: u64) -> u64 {
    let m = unsafe { sift_r3_host_meta_reads_get(meta.cast(), kind) };
    let mut paid = if m.gen_id == gen_id { m.paid } else { 0 };
    READS.with(|cell| {
        let st = cell.borrow();
        for p in &st.pending {
            if p.index == oid && p.kind == kind && p.gen_id == gen_id {
                paid = paid.wrapping_add(p.paid);
            }
        }
    });
    paid
}
pub unsafe extern "C" fn sift_scans_note(index: *mut HostRel, meta: *const SiftMetaPageData) {
    unsafe {
        let (oid, m) = (
            sift_r3_host_rel_oid(index),
            sift_r3_host_meta_reads_get(meta.cast(), SIFT_READ_SCANS),
        );
        let k = 1 + m.paid / SCANS_EXACT;
        let sample = k == 1 || sift_r3_host_prng_range(0, k - 1) == 0;
        if sample {
            reads_add_oid(oid, SIFT_READ_SCANS, 1, k);
        }
    }
}
pub unsafe extern "C" fn sift_cwbuf_decoded_note(index: *mut HostRel, gen_id: u64, rows: u64) {
    let oid = unsafe { sift_r3_host_rel_oid(index) };
    READS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.pending
            .retain(|p| !(p.index == oid && p.kind == SIFT_READ_WBUF && p.gen_id < gen_id));
    });
    reads_add_oid(oid, SIFT_READ_WBUF, gen_id, rows);
}
pub unsafe fn sift_col_marks_note(index: *mut sift_abi::HostRel, loggen: u64, instr: u64) {
    let oid = unsafe { sift_r3_host_rel_oid(index) };
    if instr > 0 {
        READS.with(|cell| {
            cell.borrow_mut().marked_here = true;
        });
    }
    reads_add_oid(oid, SIFT_READ_MARKS, loggen, instr);
}
pub fn sift_col_marks_take() -> bool {
    READS.with(|cell| {
        let mut st = cell.borrow_mut();
        let was = st.marked_here;
        st.marked_here = false;
        was
    })
}
pub unsafe extern "C" fn sift_cwbuf_decoded(
    index: *mut HostRel,
    meta: *const sift_abi::handles::SiftMetaPageData,
    gen_id: u64,
) -> u64 {
    let oid = unsafe { sift_r3_host_rel_oid(index) };
    reads_paid_oid(oid, meta.cast(), SIFT_READ_WBUF, gen_id)
}
pub unsafe extern "C" fn sift_col_marks_paid(
    index: *mut HostRel,
    meta: *const sift_abi::handles::SiftMetaPageData,
    loggen: u64,
) -> u64 {
    let oid = unsafe { sift_r3_host_rel_oid(index) };
    reads_paid_oid(oid, meta.cast(), SIFT_READ_MARKS, loggen)
}
pub unsafe extern "C" fn sift_scans_paid(
    index: *mut HostRel,
    meta: *const SiftMetaPageData,
) -> u64 {
    let oid = unsafe { sift_r3_host_rel_oid(index) };
    reads_paid_oid(oid, meta.cast(), SIFT_READ_SCANS, 1)
}
pub fn sift_reads_pending(index: u32) -> bool {
    READS.with(|cell| cell.borrow().pending.iter().any(|p| p.index == index))
}
pub(crate) unsafe fn sift_rs_r3_reads_apply_meta(
    reads: *mut CMetaReads,
    items: *const CReadsPendingItem,
    n: i32,
    scans_out: *mut CMetaReads,
) -> bool {
    unsafe {
        let mut changed = false;
        for i in 0..(n.max(0) as usize) {
            let p = &*items.add(i);
            let kind = p.kind as usize;
            if kind >= SIFT_META_READS {
                continue;
            }
            let r = &mut *reads.add(kind);
            if p.gen_id < r.gen_id {
                continue;
            }
            if p.gen_id > r.gen_id {
                *r = CMetaReads {
                    gen_id: p.gen_id,
                    paid: 0,
                };
            }
            r.paid = r.paid.wrapping_add(p.paid);
            changed = true;
        }
        if !scans_out.is_null() {
            *scans_out = *reads.add(SIFT_READ_SCANS as usize);
        }
        changed
    }
}
pub(crate) unsafe fn sift_rs_r3_reads_flush(
    index: *mut HostRel,
    wbuf_met: CReadsMetFn,
    marks_met: CReadsMetFn,
    scans: *mut CMetaReads,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let oid = sift_r3_host_rel_oid(index);
        let mut mine = [CReadsPendingItem {
            kind: 0,
            gen_id: 0,
            paid: 0,
        }; 2 * SIFT_META_READS];
        let mut n = 0usize;
        READS.with(|cell| {
            let mut st = cell.borrow_mut();
            let mut kept = 0usize;
            for i in 0..st.pending.len() {
                let item = st.pending[i];
                if item.index != oid || n == mine.len() {
                    st.pending[kept] = item;
                    kept += 1;
                } else {
                    mine[n] = CReadsPendingItem {
                        kind: item.kind,
                        gen_id: item.gen_id,
                        paid: item.paid,
                    };
                    n += 1;
                }
            }
            st.pending.truncate(kept);
        });
        if n == 0 || { sift_r3_host_recovery_in_progress() || !sift_catalog_write_ok() } {
            return SiftStatus::Ok;
        }
        let mut met = [false; SIFT_META_READS];
        for item in &mine[..n] {
            let kind = item.kind as usize;
            if kind >= SIFT_META_READS || met[kind] {
                continue;
            }
            let fn_opt = match item.kind {
                SIFT_READ_WBUF => wbuf_met,
                SIFT_READ_MARKS => marks_met,
                _ => None,
            };
            if let Some(f) = fn_opt {
                let mut is_met = false;
                let st = sift_r3_host_call_met(f, index, &mut is_met, err);
                if !st.is_ok() {
                    return st;
                }
                if is_met {
                    met[kind] = true;
                }
            }
        }
        let mut out_items = [CReadsPendingItem {
            kind: 0,
            gen_id: 0,
            paid: 0,
        }; 2 * SIFT_META_READS];
        let mut out_n = 0usize;
        for item in &mine[..n] {
            let kind = item.kind as usize;
            if kind < SIFT_META_READS && !met[kind] {
                out_items[out_n] = *item;
                out_n += 1;
            }
        }
        if out_n > 0 {
            return sift_r3_host_reads_meta_update(
                index,
                out_items.as_ptr(),
                out_n as i32,
                scans,
                err,
            );
        }
        SiftStatus::Ok
    }
}
