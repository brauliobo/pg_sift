use crate::abi::consts::FIRST_NORMAL_TRANSACTION_ID;
use crate::f2::consts::SIFT_LINEAGE_ROW_DEL;
use crate::f2::storage::abi::consts::FROZEN_TRANSACTION_ID;
use crate::f2::storage::abi::structs::CSiftRowBuf;
use crate::f2::storage::compact::exec::sift_rs_compact_filter_row_cls;
use crate::f2::storage::compact::sink::CSiftCompactRowFilter;
use crate::f2::storage::root::stor::sift_f2d_compact_drop_row_wide_try;
use core::ffi::c_int;

#[inline]
fn xid_fxid_at(next: u64, xid: u32) -> u64 {
    let mut epoch = next >> 32;
    let next_xid = next as u32;
    if xid > next_xid && epoch > 0 {
        epoch -= 1;
    }
    (epoch << 32) | u64::from(xid)
}
pub(crate) unsafe fn sift_compact_filter_row(one: &mut CSiftRowBuf, r: c_int, f: &mut CSiftCompactRowFilter) -> bool {
    unsafe {
        let ru = r as usize;
        let row = f.row0.wrapping_add(r as u32);
        let xmin = one.xmins()[ru];
        let is_dead = if !f.dead.is_null() {
            let word_ptr = *f.dead.add(f.granule as usize);
            !word_ptr.is_null() && ((*word_ptr.add((row >> 6) as usize) >> (row & 63)) & 1) != 0
        } else {
            false
        };
        let xst = if !(!f.keep_dead && is_dead) && xmin >= FIRST_NORMAL_TRANSACTION_ID {
            (crate::host::bindings().crt.sift_xid_horizon_status)(f.hc.cast(), xmin)
        } else {
            0
        };
        let cls = sift_rs_compact_filter_row_cls(f.keep_dead, is_dead, xmin, xst);
        let res = &mut *f.res;
        res.rows_in += 1;
        if (cls & 3) == 0 {
            let [_, _, subxid] = one.version_mut(ru);
            *subxid = 0;
            return false;
        }
        if (cls & 3) == 1 {
            if (cls & 4) != 0 && !f.settled.is_null() {
                *f.settled.add((row >> 6) as usize) |= 1u64 << (row & 63);
            }
            if (cls & 8) != 0 {
                let fx = xid_fxid_at((*f.hc.cast::<crate::host::CXidHorizonCache>()).next.value, xmin);
                if fx > res.stripped {
                    res.stripped = fx;
                }
            }
            res.frozen += 1;
            let [vxmin, vcmin, vsubxid] = one.version_mut(ru);
            *vxmin = FROZEN_TRANSACTION_ID;
            *vcmin = 0;
            *vsubxid = 0;
            return false;
        }
        if (cls & 3) == 2 {
            res.dead_dropped += 1;
        } else {
            res.aborted_dropped += 1;
        }
        if !f.fold_buf.is_null() {
            (crate::host::bindings().scope.sift_f2s_lineage_fold_add)(
                f.fold_buf.cast(),
                f.part_gen,
                one.tids()[ru],
                f.granule,
                row as u16,
                SIFT_LINEAGE_ROW_DEL,
            );
        }
        sift_pg_base::pg::frame::pg_result(f.rel, || sift_f2d_compact_drop_row_wide_try(&*f.rel, one, r, &mut *f.wide));
        true
    }
}
pub(crate) fn sift_compact_row_bytes_of(rb: &CSiftRowBuf) -> usize {
    let r = rb;
    let slot = r.row_slot_bytes as usize;
    let base = (r.max.max(0) as usize).saturating_mul(slot);
    let extra = (r.mem_bytes as usize).saturating_sub(base);
    slot + extra / (r.n.max(1) as usize)
}
