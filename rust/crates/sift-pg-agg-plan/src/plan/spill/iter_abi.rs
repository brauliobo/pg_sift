use crate::c::sift_host_free;
use crate::hooks::sift_ht_destroy;
use crate::plan::node::OwnedSlot;
use crate::plan::spill::iter::{RsGroupSpillIter, SpillPartitionFrame};
use crate::plan::spill::set::{RsGroupSpill, SIFT_SPILL_MAX_DEPTH};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_agg_abi::vector::{CSiftRecBuf, CSiftSaltedHT, SIFT_HT_NO_EXT};
use sift_pg_base::zero::FromZeros;

impl RsGroupSpillIter {
    pub fn begin(s: &mut RsGroupSpill, budget: u64, consume: bool) -> Result<Box<Self>, SiftError> {
        s.top.seal(&mut s.open_files, &mut s.bytes)?;
        Ok(Box::new(Self {
            sp: s,
            owned_slot: ptr::null_mut(),
            budget,
            consume,
            rec_c: CSiftRecBuf { p: ptr::null_mut(), cap: 0 },
            rec: Vec::new(),
            chunk: Vec::new(),
            stack: [SpillPartitionFrame { next: 0 }; SIFT_SPILL_MAX_DEPTH + 1],
            top: 0,
            ht: FromZeros::new_zeroed(),
            live: false,
        }))
    }
    pub fn set_owned(&mut self, slot: *mut OwnedSlot) {
        self.owned_slot = slot;
    }
    pub fn cxt(&self) -> *mut HostMemCtx {
        self.spill().cxt
    }
    pub fn owned(&self) -> *mut OwnedSlot {
        self.owned_slot
    }
    pub fn next_ht(&mut self) -> Result<*const CSiftSaltedHT, SiftError> {
        if self.live {
            // SAFETY: `self.ht` is live from the previous `next_ht` return.
            unsafe { sift_ht_destroy(&mut self.ht) };
        }
        self.live = false;
        let mut out: *const CSiftSaltedHT = ptr::null();
        while self.top >= 0 && out.is_null() {
            if self.spill().run.is_some() {
                let is_dist = self.spill().shape_ref().ext_dist_off != SIFT_HT_NO_EXT;
                let live = if is_dist { self.sort_load_distinct()? } else { self.sort_load()? };
                self.live = live;
                if live {
                    out = &self.ht;
                }
                continue;
            }
            let at = self.top as usize;
            let (nparts, per_part, depth, p) = {
                let s = self.spill().set_at(at)?;
                let nparts = s.nparts as usize;
                let p = (self.stack[at].next as usize..nparts)
                    .find(|&idx| if s.per_part { s.files[idx].is_some() } else { s.tail[idx].is_some() })
                    .unwrap_or(nparts);
                (nparts, s.per_part, s.depth as usize, p)
            };
            if p == nparts {
                if at > 0 {
                    let sp = self.spill_mut();
                    if let Some(mut child) = sp.open[depth].take() {
                        child.close_files(&mut sp.open_files);
                    }
                } else if self.consume {
                    let sp = self.spill_mut();
                    if sp.top.file.take().is_some() {
                        sp.open_files = sp.open_files.saturating_sub(1);
                    }
                }
                self.top -= 1;
                continue;
            }
            self.stack[at].next = (p + 1) as u32;
            self.live = self.iter_load(at, p)?;
            if self.consume || depth > 0 {
                let sp = self.spill_mut();
                let s = sp.set_at_mut(at)?;
                if per_part {
                    let had = s.files[p].take().is_some();
                    if had {
                        sp.open_files = sp.open_files.saturating_sub(1);
                    }
                } else {
                    s.tail[p] = None;
                }
            }
            if self.live {
                out = &self.ht;
            }
        }
        Ok(out)
    }
    pub fn close(&mut self) {
        if self.live {
            // SAFETY: `self.ht` is live.
            unsafe { sift_ht_destroy(&mut self.ht) };
            self.live = false;
        }
        self.sort_end();
        if !self.rec_c.p.is_null() {
            // SAFETY: `self.rec_c.p` was allocated by the host spill buffer.
            unsafe { sift_host_free(self.rec_c.p) };
            self.rec_c.p = ptr::null_mut();
        }
    }
}

pub unsafe fn gspill_iter_drop_mem_inner(p: *mut RsGroupSpillIter) {
    // SAFETY: `p` was created via `Box::into_raw` in `gspill_iter_begin_res`.
    unsafe { sift_pg_base::guard::drop_raw_box(p) };
}
