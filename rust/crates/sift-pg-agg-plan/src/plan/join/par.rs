use crate::plan::common::{c_slice, c_slice_mut};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use sift_planner::join::exec::{jpar_buf_append, jpar_buf_cap, jpar_next_rec, jpar_worker_budget};
pub fn sift_rs_jpar_worker_budget(total_budget: u64, nparticipants: u32) -> u64 {
    jpar_worker_budget(total_budget, nparticipants)
}
pub fn sift_rs_jpar_buf_cap(est_build_bytes: u64, total_budget: u64, nparticipants: u32) -> u64 {
    jpar_buf_cap(est_build_bytes, total_budget, nparticipants)
}
#[derive(Debug)]
pub struct SiftRsJparBufAppendArgs {
    pub data_base: *mut u8,
    pub buf_cap: u64,
    pub buf_used: *mut u64,
    pub rec_count: *mut u64,
    pub key: *const u8,
    pub klen: u32,
    pub key_null: bool,
    pub payload: *const u8,
    pub plen: u32,
}
pub unsafe fn sift_rs_jpar_buf_append(
    SiftRsJparBufAppendArgs {
        data_base,
        buf_cap,
        buf_used,
        rec_count,
        key,
        klen,
        key_null,
        payload,
        plen,
    }: SiftRsJparBufAppendArgs,
) -> bool {
    let (buf, used, count, ks, ps) = unsafe {
        (
            c_slice_mut(data_base, buf_cap as usize),
            &mut *buf_used,
            &mut *rec_count,
            c_slice(key, klen as usize),
            c_slice(payload, plen as usize),
        )
    };
    jpar_buf_append(buf, used, count, ks, key_null, ps)
}
#[derive(Debug)]
pub struct SiftRsJparNextRecArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub data_base: *const u8,
    pub buf_used: u64,
    pub off_io: &'a0 mut u64,
    pub key_out: &'a1 mut *const u8,
    pub klen_out: &'a2 mut u32,
    pub key_null_out: &'a3 mut bool,
    pub pay_out: &'a4 mut *const u8,
    pub plen_out: &'a5 mut u32,
}
pub unsafe fn sift_rs_jpar_next_rec(
    SiftRsJparNextRecArgs {
        data_base,
        buf_used,
        off_io,
        key_out,
        klen_out,
        key_null_out,
        pay_out,
        plen_out,
    }: SiftRsJparNextRecArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let (buf, off, ko, klo, kno, po, plo) = (
            c_slice(data_base, buf_used as usize),
            &mut *off_io,
            &mut *key_out,
            &mut *klen_out,
            &mut *key_null_out,
            &mut *pay_out,
            &mut *plen_out,
        );
        let Some(rec) = jpar_next_rec(buf, off) else {
            return false;
        };
        {
            *ko = data_base.add(rec.key_off);
            *po = data_base.add(rec.pay_off);
        }
        *klo = rec.klen;
        *kno = rec.key_null;
        *plo = rec.plen;
        true
    }
}
pub unsafe fn sift_rs_jpar_atomic_max_u64(dst: *mut u64, val: u64) {
    let atom = unsafe { &*dst.cast::<AtomicU64>() };
    let _ = atom.fetch_max(val, Ordering::AcqRel);
}
pub unsafe fn sift_rs_jpar_atomic_max_u32(dst: *mut u32, val: u32) {
    let atom = unsafe { &*dst.cast::<AtomicU32>() };
    let _ = atom.fetch_max(val, Ordering::AcqRel);
}
