use super::winpart::CSiftParWinItem;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_agg_exec::par::win_slots::ParWinSlotRing;
use sift_host::SiftError;
#[derive(Debug)]
pub struct RsParWinRing {
    ring: ParWinSlotRing,
    ord_ptrs: Vec<Vec<*const i64>>,
    ord_null_ptrs: Vec<Vec<*const u8>>,
    arg_ptrs: Vec<Vec<*const i64>>,
    arg_null_ptrs: Vec<Vec<*const u8>>,
}
pub(super) fn new_ring(nslots: u32, n_part: c_int, n_ord: c_int, ha: Vec<bool>) -> Box<RsParWinRing> {
    let ns = nslots as usize;
    let np = n_part.max(0) as usize;
    let no = n_ord.max(0) as usize;
    let nf = ha.len();
    let ring = ParWinSlotRing::new(ns, np, no, ha);
    Box::new(RsParWinRing {
        ring,
        ord_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        ord_null_ptrs: (0..ns).map(|_| vec![ptr::null(); no]).collect(),
        arg_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
        arg_null_ptrs: (0..ns).map(|_| vec![ptr::null(); nf]).collect(),
    })
}
pub unsafe extern "C" fn sift_rs_par_win_ring_drop(p: *mut c_void) {
    unsafe { sift_pg_base::guard::drop_raw_box(p.cast::<RsParWinRing>()) };
}
impl RsParWinRing {
    pub(super) fn clear(&mut self, item: u32) {
        self.ring.slots[item as usize].clear_for_fill()
    }
    pub(super) fn shrink(&mut self, item: u32, target: u32) {
        self.ring.slots[item as usize].shrink_if_oversized(target as usize)
    }
    pub(super) fn starts_part(&self, key: (&[i64], &[u8])) -> bool {
        self.ring.starts_partition(key.0, key.1)
    }
    pub(super) fn start_part(&mut self, item: u32, key: (&[i64], &[u8])) {
        self.ring.slots[item as usize].start_partition();
        self.ring.set_partition_key(key.0, key.1);
    }
    pub(super) fn push(
        &mut self,
        slot_idx: u32,
        tag: u64,
        row: WinRow<'_>,
        row_bytes_step: u64,
        max_part_bytes: u64,
    ) -> bool {
        let WinRow { ord: ov, ord_null: on, arg: av, arg_null: an } = row;
        self.ring.slots[slot_idx as usize].push_row(tag, ov, on, av, an, &self.ring.has_arg);
        self.ring.rows_in += 1;
        self.ring.part_bytes += row_bytes_step;
        self.ring.part_bytes > max_part_bytes
    }
    pub(super) fn spill_trailing(
        &mut self,
        slot_idx: u32,
        mut put: impl FnMut(u64, WinRow<'_>) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let (no, nf) = (self.ring.n_ord, self.ring.nfuncs);
        let slot = &mut self.ring.slots[slot_idx as usize];
        let from = slot.pstart[slot.nparts - 1] as usize;
        let end = slot.n;
        let mut ov = [0i64; 64];
        let mut on = [0u8; 64];
        let mut av = [0i64; 64];
        let mut an = [0u8; 64];
        for j in from..end {
            for k in 0..no {
                ov[k] = slot.ord[k][j];
                on[k] = slot.ord_null[k][j];
            }
            for f in 0..nf {
                if self.ring.has_arg[f] {
                    av[f] = slot.arg[f][j];
                    an[f] = slot.arg_null[f][j];
                }
            }
            put(slot.tag[j], WinRow { ord: &ov[..no], ord_null: &on[..no], arg: &av[..nf], arg_null: &an[..nf] })?;
        }
        slot.truncate_trailing_partition();
        Ok(())
    }
    pub(super) fn seal(&mut self, slot_idx: u32) -> CSiftParWinItem {
        let idx = slot_idx as usize;
        let nf = self.ring.nfuncs;
        let no = self.ring.n_ord;
        let slot = &mut self.ring.slots[idx];
        slot.seal(nf);
        for k in 0..no {
            self.ord_ptrs[idx][k] = slot.ord[k].as_ptr();
            self.ord_null_ptrs[idx][k] = slot.ord_null[k].as_ptr();
        }
        for f in 0..nf {
            if self.ring.has_arg[f] {
                self.arg_ptrs[idx][f] = slot.arg[f].as_ptr();
                self.arg_null_ptrs[idx][f] = slot.arg_null[f].as_ptr();
            } else {
                self.arg_ptrs[idx][f] = ptr::null();
                self.arg_null_ptrs[idx][f] = ptr::null();
            }
        }
        CSiftParWinItem {
            n: slot.n as u32,
            nparts: slot.nparts as u32,
            pstart: slot.pstart.as_ptr(),
            tag: slot.tag.as_ptr(),
            ord: self.ord_ptrs[idx].as_ptr(),
            ord_null: self.ord_null_ptrs[idx].as_ptr(),
            arg: self.arg_ptrs[idx].as_ptr(),
            arg_null: self.arg_null_ptrs[idx].as_ptr(),
            perm: slot.perm.as_mut_ptr(),
            tmp: slot.tmp.as_mut_ptr(),
            peer: slot.peer.as_mut_ptr(),
            otag: slot.otag.as_mut_ptr(),
            res: slot.res_raw.as_mut_ptr().cast(),
            res_nulls: slot.res_nulls.as_mut_ptr(),
        }
    }
    pub(super) fn len(&self, item: u32) -> u32 {
        self.ring.slots[item as usize].n as u32
    }
}
pub(super) struct WinRow<'a> {
    pub ord: &'a [i64],
    pub ord_null: &'a [u8],
    pub arg: &'a [i64],
    pub arg_null: &'a [u8],
}

#[test]
fn spill_keeps_the_previous_partition_and_preserves_rows_on_error() -> Result<(), SiftError> {
    let mut ring = new_ring(1, 1, 1, vec![true, false]);
    let row = || WinRow { ord: &[7], ord_null: &[0], arg: &[11, 42], arg_null: &[1, 0] };
    ring.start_part(0, (&[1], &[0]));
    assert!(!ring.push(0, 1, row(), 8, 8));
    ring.start_part(0, (&[2], &[0]));
    assert!(!ring.push(0, 2, row(), 8, 8));
    assert!(ring.push(0, 3, row(), 8, 8));
    assert!(ring.spill_trailing(0, |_, _| Err(SiftError::invariant("spill failed"))).is_err());
    assert_eq!(ring.len(0), 3);
    let mut tags = Vec::new();
    ring.spill_trailing(0, |tag, row| {
        tags.push(tag);
        assert_eq!(row.ord, &[7]);
        assert_eq!(row.ord_null, &[0]);
        assert_eq!(row.arg, &[11, 0]);
        assert_eq!(row.arg_null, &[1, 0]);
        Ok(())
    })?;
    assert_eq!(tags, [2, 3]);
    let sealed = ring.seal(0);
    assert_eq!((sealed.n, sealed.nparts), (1, 1));
    assert_eq!(ring.ring.slots[0].tag, [1]);
    assert_eq!(ring.ring.slots[0].pstart, [0, 1]);
    Ok(())
}
