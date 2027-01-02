use crate::common::{call_eb, sift_f2e_pg_pdel_idx_has};
use crate::leaf::pg::{
    cdi_gran_remaps, pdel_may_hit, sift_f2as_pg_array_layout_valid, sift_f2as_pg_cdi_changes,
    sift_f2as_pg_cdi_remap_tids, sift_f2as_pg_dv_granule, sift_f2as_pg_dv_mask64, sift_f2as_pg_f2_rel,
    sift_f2as_pg_gran_read, sift_f2as_pg_l0_slab_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
};
use crate::sink::children::elem_runs;
use crate::sink::pull::Pull;
use crate::source::small::CSiftF2ExtBatch;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, init_live_mask, live_any,
    live_slice_any, pull_array_unheld, pull_gen_skipped,
};
use sift_host::SiftError;
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::{SIFT_F2_ELEMS_MAYBE, SIFT_F2_ELEMS_NONE_DICT};
use sift_pg_f2_storage::storage::abi::structs::{CSiftF2Rel, CSiftPartitionEntry};
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_rs_f2_pull_prune_elems, sift_rs_f2_pull_prune_entry, sift_rs_f2_pull_prune_part, sift_rs_f2_pull_prune_rows,
};
use sift_vec::VEC_LEN;

pub use crate::sink::pull::{sift_r3_rs_pull_next, sift_r3_rs_pull_payload, sift_r3_rs_pull_tag};

const PULL_LIVE_MIN_WORDS: usize = 512;

impl Pull {
    fn poison_live_by_tag(
        &mut self,
        leaf: c_int,
        tag: &mut [u8],
        nrows: usize,
        pred: impl Fn(u8) -> bool,
    ) -> Result<(), SiftError> {
        // SAFETY: `self.granule.view` is open and `tag`, `live`, `poison` hold `nrows` entries.
        unsafe {
            call_eb(|eb| {
                sift_f2as_pg_gran_read(
                    ptr::from_mut(&mut self.granule.view).cast(),
                    leaf,
                    2,
                    tag.as_mut_ptr().cast(),
                    ptr::null_mut(),
                    0,
                    eb,
                )
            })?;
            let words = nrows.div_ceil(64);
            let poison_sl = opt_slice_mut(self.granule.poison, words);
            for (w, &orig) in opt_slice(self.granule.live, words).iter().enumerate() {
                let mut bits = orig;
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if pred(tag[w * 64 + b]) {
                        poison_sl[w] |= 1u64 << b;
                    }
                }
            }
            Ok(())
        }
    }

    fn init_live_in_gcx(&mut self, dead: Option<&[u64]>) -> Result<*mut u64, SiftError> {
        let n = self.granule.n;
        let words = (n as usize).div_ceil(64);
        let alloc_words = words.max(PULL_LIVE_MIN_WORDS) + 1;
        let p_live = self.gran_cx.alloc_zeroed::<u64>(alloc_words)?;
        // SAFETY: `p_live` has `alloc_words` zeroed u64s.
        let sl = unsafe { opt_slice_mut(p_live, alloc_words) };
        init_live_mask(dead, n, sl);
        self.granule.live = p_live;
        Ok(p_live)
    }

    fn apply_pending_deletes(&mut self, any_tid: bool) {
        let px = self.place.entry.px;
        if px.is_null() || !any_tid {
            return;
        }
        let n = self.granule.n as usize;
        let words = n.div_ceil(64);
        // SAFETY: `live` has at least `words` u64s and `tids` has `n` entries.
        unsafe {
            let live_sl = opt_slice_mut(self.granule.live, words);
            let tids_sl = opt_slice(self.granule.tids, n);
            for (w, word) in live_sl.iter_mut().enumerate() {
                let mut bits = *word;
                while bits != 0 {
                    let b = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    if sift_f2e_pg_pdel_idx_has(px, tids_sl[w * 64 + b]) {
                        *word &= !(1u64 << b);
                    }
                }
            }
        }
    }

    fn begin_granule(&mut self) -> Result<bool, SiftError> {
        self.reset_granule()?;
        // SAFETY: switches to `gran_cx` for granule-scoped host allocations.
        unsafe {
            let _mcxt = self.gran_cx.switch();
            let mut dead = [0u64; SIFT_DV_MASK_WORDS];
            let g = self.granule.g;
            let dg = self.place.dv.as_ref().map_or(ptr::null(), |dv| sift_f2as_pg_dv_granule(dv, g));
            call_eb(|eb| {
                sift_f2as_pg_lazy_gran_open(
                    self.rel,
                    self.place.part,
                    g,
                    ptr::from_ref(&opt_slice(self.place.dir, g as usize + 1)[g as usize]),
                    ptr::from_mut(&mut self.granule.lazy),
                    ptr::from_mut(&mut self.granule.view).cast(),
                    eb,
                )
            })?;
            let nrows = u32::from(self.granule.lazy.gd.nrows);
            let any_dead = !dg.is_null() && call_eb(|eb| sift_f2as_pg_dv_mask64(dg, self.snap, &mut dead, eb))? > 0;
            self.granule.n = nrows;
            self.granule.next = 0;
            if any_dead {
                self.stats.dirty_rows += i64::from(nrows);
            }
            let p_live = self.init_live_in_gcx(if any_dead { Some(&dead) } else { None })?;
            let words = (nrows as usize).div_ceil(64);
            if !live_any(opt_slice(p_live, words), nrows) {
                self.stats.granules_read += 1;
                self.granule.n = 0;
                return Ok(false);
            }
            sift_rs_f2_pull_prune_rows(
                &*ptr::from_ref(&self.prune).cast(),
                &mut *ptr::from_mut(&mut self.granule.lazy).cast(),
                &*ptr::from_ref(&self.granule.view).cast(),
                g,
                opt_slice_mut(p_live, words),
            )?;
            if !live_any(opt_slice(p_live, words), nrows) {
                self.stats.granules_read += 1;
                self.granule.n = 0;
                return Ok(false);
            }
            let mut nc = 1usize;
            self.chunks[0] = 0;
            for gr in self.groups.iter() {
                if gr.spec.leaf >= 0 {
                    self.chunks[nc] = gr.spec.leaf + 1;
                    nc += 1;
                }
            }
            call_eb(|eb| {
                sift_f2as_pg_lazy_gran_load(
                    self.rel,
                    ptr::from_mut(&mut self.granule.lazy),
                    self.chunks.as_mut_ptr(),
                    nc as c_int,
                    eb,
                )
            })?;
            let tids = self.gran_cx.alloc_uninit::<u64>((nrows as usize).max(1))?.cast::<u64>();
            call_eb(|eb| {
                sift_f2as_pg_gran_read(
                    ptr::from_mut(&mut self.granule.view).cast(),
                    0,
                    0,
                    tids.cast(),
                    ptr::null_mut(),
                    0,
                    eb,
                )
            })?;
            let gm = sift_f2as_pg_cdi_changes(self.place.cd, g);
            self.granule.changes = gm;
            if let Some(gm_ref) = gm.as_ref() {
                call_eb(|eb| sift_f2as_pg_cdi_remap_tids(gm_ref, opt_slice_mut(tids, nrows as usize), eb))?;
            }
            let px = self.place.entry.px;
            let any_pdel = cdi_gran_remaps(gm.as_ref())
                || (!px.is_null()
                    && !self.place.tix.is_null()
                    && pdel_may_hit(px, ptr::from_ref(&opt_slice(self.place.tix, g as usize + 1)[g as usize])));
            self.granule.tids = tids;
            self.apply_pending_deletes(any_pdel);
            if !live_any(opt_slice(p_live, words), nrows) {
                self.stats.granules_read += 1;
                self.granule.n = 0;
                return Ok(false);
            }
            if !self.groups.is_empty() {
                let p_poison = self.gran_cx.alloc_zeroed::<u64>(words + 1)?;
                self.granule.poison = p_poison;
                for gu in 0..self.groups.len() {
                    if self.groups[gu].spec.image != 0 {
                        self.image_group(gu)?;
                    } else {
                        let doc_valid = self.gran_cx.alloc_zeroed::<u64>(words + 1)?;
                        let leaf = self.groups[gu].spec.leaf;
                        let absent_empty = self.groups[gu].spec.absent_empty;
                        let ok = leaf >= 0
                            && call_eb(|eb| {
                                sift_f2as_pg_array_layout_valid(
                                    &self.granule.view,
                                    leaf,
                                    &mut self.groups[gu].lay,
                                    opt_slice_mut(doc_valid, words + 1),
                                    eb,
                                )
                            })?;
                        self.groups[gu].doc_valid = doc_valid;
                        self.groups[gu].has_layout = ok;
                        if !ok {
                            self.no_layout(gu)?;
                        } else {
                            let tag_ptr = self.gran_cx.alloc_aligned((nrows as usize).max(1), 1, false)?;
                            let tag_sl = opt_slice_mut(tag_ptr, (nrows as usize).max(1));
                            self.poison_live_by_tag(leaf, tag_sl, nrows as usize, |tg| {
                                pull_array_unheld(
                                    tg,
                                    absent_empty,
                                    SIFT_COLTAG_UNKNOWN,
                                    SIFT_COLTAG_NONE,
                                    SIFT_COLTAG_ROOTKEY,
                                )
                            })?;
                            self.groups[gu].n_elems = self.groups[gu].lay.n_elems;
                        }
                    }
                }
                for (pw, &lw) in opt_slice_mut(p_poison, words).iter_mut().zip(opt_slice(p_live, words)) {
                    *pw &= lw;
                }
                self.poison_group_patches();
            }
            let mut elems = SIFT_F2_ELEMS_MAYBE;
            if self.spec.nelem_pred > 0 && !self.groups.is_empty() && self.groups[0].has_layout {
                elems = sift_rs_f2_pull_prune_elems(
                    &*ptr::from_ref(&self.prune).cast(),
                    &*ptr::from_ref(&self.granule.view).cast(),
                    g,
                    self.groups[0].n_elems,
                )? as u32;
            }
            if elems != SIFT_F2_ELEMS_MAYBE {
                let any_lp = opt_slice(self.granule.poison, words)
                    .iter()
                    .zip(opt_slice(p_live, words))
                    .any(|(&pw, &lw)| (pw & lw) != 0);
                if !any_lp {
                    if elems == SIFT_F2_ELEMS_NONE_DICT {
                        self.stats.granules_elem_dict_skipped += 1;
                    } else {
                        self.stats.granules_elem_skipped += 1;
                    }
                    self.granule.n = 0;
                    return Ok(false);
                }
                let zero = self.zero_layout()?;
                for gr in self.groups.iter_mut() {
                    gr.lay = zero;
                    gr.n_elems = 0;
                }
                self.stats.granules_elem_elided += 1;
            }
            let mut bnc = 0usize;
            for col in self.columns.iter() {
                self.chunks[bnc] = col.spec.leaf + 1;
                bnc += 1;
            }
            for mask in self.masks.iter() {
                self.chunks[bnc] = mask.spec.leaf + 1;
                bnc += 1;
            }
            call_eb(|eb| {
                sift_f2as_pg_lazy_gran_load(
                    self.rel,
                    ptr::from_mut(&mut self.granule.lazy),
                    self.chunks.as_mut_ptr(),
                    bnc as c_int,
                    eb,
                )
            })?;
            if !self.groups.is_empty() {
                let tag_ptr = self.gran_cx.alloc_aligned((nrows as usize).max(1), 1, false)?;
                let tag_sl = opt_slice_mut(tag_ptr, (nrows as usize).max(1));
                for i in 0..self.columns.len() {
                    let leaf = self.columns[i].spec.leaf;
                    if leaf < 0 || !opt_slice(self.key_leaf, (leaf as usize) + 1)[leaf as usize] {
                        continue;
                    }
                    self.poison_live_by_tag(leaf, tag_sl, nrows as usize, |tg| tg != 0 && tg != SIFT_COLTAG_JNULL)?;
                }
                let live_sl = opt_slice(p_live, words);
                for gr in self.groups.iter_mut() {
                    if gr.has_layout && gr.spec.image == 0 {
                        let out_cap = (nrows as usize) / 2 + 1;
                        let out = self.gran_cx.alloc_uninit::<[u32; 2]>(out_cap)?;
                        let offsets = opt_slice(gr.lay.offsets, (nrows as usize) + 1);
                        let (nruns, every) =
                            elem_runs(offsets, live_sl, nrows, gr.lay.n_elems, opt_slice_mut(out, out_cap));
                        gr.runs = out.cast();
                        gr.nruns = nruns;
                        gr.every_elem = every;
                    }
                }
                self.decode_groups()?;
            }
            self.stats.granules_read += 1;
            Ok(true)
        }
    }

    fn read_slab(&mut self, f: &CSiftF2Rel) -> Result<bool, SiftError> {
        let ncols = f.ncols().max(1);
        let mut want = vec![false; ncols];
        self.mark_spec_col_mask_leaves(&mut want);
        unsafe {
            call_eb(|eb| {
                sift_f2as_pg_l0_slab_read(
                    &*self.rel,
                    self.place.entry.head.part_id,
                    None,
                    self.place.entry.tail.l0_head,
                    &mut self.granule.rb,
                    &f.spec,
                    self.snap.as_ref(),
                    Some(&want),
                    false,
                    eb,
                )
            })
        }
    }

    fn begin_slab(&mut self) -> Result<(), SiftError> {
        self.reset_granule()?;
        // SAFETY: switches to `gran_cx` for slab-scoped allocations.
        unsafe {
            let _mcxt = self.gran_cx.switch();
            self.place.slab_pending = false;
            let f_ptr = call_eb(|eb| sift_f2as_pg_f2_rel(self.rel, eb))?;
            if f_ptr.is_null() {
                return Ok(());
            }
            let f = &*f_ptr;
            self.granule.rb = ptr::null_mut();
            call_eb(|eb| {
                sift_f2as_pg_l0_slab_read(
                    &*self.rel,
                    0,
                    None,
                    u32::MAX,
                    &mut self.granule.rb,
                    &f.spec,
                    None,
                    None,
                    false,
                    eb,
                );
            })?;
            let href = self.read_slab(f)?;
            let rb = &*self.granule.rb;
            let n = rb.n.max(0) as u32;
            self.granule.slab_visible = !self.snap.is_null() && href;
            self.granule.changes = ptr::null();
            self.granule.n = n;
            self.granule.next = 0;
            self.granule.tids = rb.tid.cast_const();
            self.init_live_in_gcx(None)?;
            self.apply_pending_deletes(true);
            let words = (n as usize).div_ceil(64) + 1;
            let p_poison = self.gran_cx.alloc_uninit::<u64>(words)?.cast::<u64>();
            opt_slice_mut(p_poison, words).fill(u64::MAX);
            self.granule.poison = p_poison;
            for g in 0..self.groups.len() {
                self.no_layout(g)?;
            }
            Ok(())
        }
    }

    fn index_advance(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.spec`, `self.place`, and `self.prune` are valid for the scan.
        unsafe {
            loop {
                if self.place.reading && self.next_granule()? {
                    if self.begin_granule()? {
                        return Ok(true);
                    }
                    self.granule.n = 0;
                    continue;
                }
                if !self.spec.gran_bail.is_null() && *self.spec.gran_bail {
                    return Ok(false);
                }
                self.place.reading = false;
                if self.place.slab_pending {
                    self.begin_slab()?;
                    if self.granule.n > 0 {
                        return Ok(true);
                    }
                    continue;
                }
                if let Some(part_gen) = self.advance_part_gen() {
                    let skipped = if !self.spec.skip_gens.is_null() && self.spec.nskip_gens > 0 {
                        let gens = opt_slice(self.spec.skip_gens, self.spec.nskip_gens as usize);
                        pull_gen_skipped(gens, part_gen)
                    } else {
                        false
                    };
                    let np = self.place.entry.next_part;
                    let pruned = skipped
                        || sift_rs_f2_pull_prune_part(
                            &*ptr::from_ref(&self.prune).cast(),
                            &self.place.entry.head,
                            &*ptr::from_ref(&opt_slice(self.place.entry.parts, np + 1)[np]).cast(),
                            Some(&mut *ptr::from_mut(&mut self.stats).cast()),
                        )?;
                    if pruned {
                        self.place.entry.next_part += 1;
                        self.stats.parts_skipped += 1;
                    } else {
                        self.begin_part()?;
                    }
                    continue;
                }
                let Some((plan_ptr, ent)) = self.advance_entry().map(|(p, e)| (ptr::from_ref(p), e)) else {
                    return Ok(false);
                };
                let parts_arr = (&*plan_ptr).partitions().as_ptr().cast::<CSiftPartitionEntry>();
                if sift_rs_f2_pull_prune_entry(
                    &*ptr::from_ref(&self.prune).cast(),
                    &opt_slice(parts_arr, ent + 1)[ent],
                )? {
                    self.place.next_entry += 1;
                    self.stats.partitions_skipped += 1;
                    continue;
                }
                self.begin_entry(&*plan_ptr, ent)?;
            }
        }
    }

    fn fill_elems(&mut self, g: usize, off: u16, cnt: u16) {
        let gr = &self.groups[g];
        let es = &mut self.elems[g];
        let off_u = usize::from(off);
        let cnt_u = usize::from(cnt);
        let word_off = off_u / 64;
        let words_end = (off_u + cnt_u).div_ceil(64).max(word_off + 1);
        // SAFETY: `off_u + cnt <= granule.n` and `gr.lay`, `poison`, `doc_valid` cover `granule.n`.
        unsafe {
            let offs = if gr.has_layout { opt_slice(gr.lay.offsets, off_u + cnt_u + 1) } else { &[] };
            es.layout = CSiftArrayLayout {
                n_parents: u32::from(cnt),
                n_elems: gr.lay.n_elems,
                block_elem_off: opt_slice(gr.lay.block_elem_off, words_end)
                    .get(word_off..)
                    .map_or(ptr::null(), <[u32]>::as_ptr),
                lengths: opt_slice(gr.lay.lengths, off_u + cnt_u).get(off_u..).map_or(ptr::null(), <[u32]>::as_ptr),
                offsets: offs.get(off_u..).map_or(ptr::null(), <[u32]>::as_ptr),
            };
            es.n_elems = gr.n_elems;
            es.elem_lo = offs.get(off_u).copied().unwrap_or(0);
            es.elem_hi = offs.get(off_u + cnt_u).copied().unwrap_or(0);
            es.gcx_gen = self.granule.gcx_gen;
            for c in 0..gr.spec.nchild.max(0) as usize {
                es.child_data[c] = gr.child_data[c].cast_const();
                es.child_valid[c] = gr.child_valid[c].cast_const();
                es.child_type[c] = gr.child_type[c];
                es.child_dict[c] = gr.child_dict[c].cast_const();
            }
            es.poison = opt_slice(self.granule.poison, words_end).get(word_off..).map_or(ptr::null(), <[u64]>::as_ptr);
            es.doc_valid = opt_slice(gr.doc_valid, words_end).get(word_off..).map_or(ptr::null(), <[u64]>::as_ptr);
        }
    }

    pub(crate) fn next_batch(&mut self) -> Result<*const CSiftF2ExtBatch, SiftError> {
        unsafe {
            let off: u16;
            let cnt: u16;
            loop {
                while self.granule.next >= self.granule.n {
                    // SAFETY: host interrupt check.
                    sift_pg_base::pg::error::pg_try(|eb| sift_host_check_interrupts(eb))?;
                    let ok = if self.table.is_some() { self.table_advance()? } else { self.index_advance()? };
                    if !ok {
                        return Ok(ptr::null());
                    }
                }
                let (cur_off, cur_n) = (self.granule.next, self.granule.n);
                let take = (cur_n - cur_off).min(VEC_LEN as u32) as u16;
                self.granule.next = cur_off + u32::from(take);
                let words = (cur_n as usize).div_ceil(64);
                // SAFETY: `granule.live` has at least `words` u64s.
                let live_sl = opt_slice(self.granule.live, words);
                if live_slice_any(live_sl, cur_off as u16, take) {
                    off = cur_off as u16;
                    cnt = take;
                    break;
                }
            }
            self.granule.slice_off = off;
            if self.table.is_some() {
                self.table_fill_slice(off, cnt)?;
            } else {
                self.index_fill_slice(off, cnt)?;
            }
            for grp_i in 0..self.groups.len() {
                self.fill_elems(grp_i, off, cnt);
            }
            let visible = self.table.is_some() || (self.granule.is_slab() && self.granule.slab_visible);
            let part = if self.place.reading { self.place.pd.cast() } else { ptr::null() };
            // SAFETY: `self.out` is a dedicated allocation in `cx`; `tids` and `live` cover `off..off+cnt`.

            let (off_u, cnt_u) = (usize::from(off), usize::from(cnt));
            let w0 = off_u / 64;
            let wend = (off_u + cnt_u).div_ceil(64).max(w0 + 1);
            *self.out = CSiftF2ExtBatch {
                n: cnt,
                col: self.vec.as_ptr(),
                masks: self.mask_in.as_ptr().cast(),
                tid: opt_slice(self.granule.tids, off_u + cnt_u).get(off_u..).map_or(ptr::null(), <[u64]>::as_ptr),
                live: opt_slice(self.granule.live, wend).get(w0..).map_or(ptr::null(), <[u64]>::as_ptr),
                elem: if self.groups.is_empty() { ptr::null() } else { self.elems.as_ptr().cast() },
                visible,
                part,
                granule: self.granule.g,
            };

            Ok(self.out.cast_const())
        }
    }

    pub(crate) fn payload(&mut self, i: c_int, row: u16, len: &mut u32) -> Result<*const c_char, SiftError> {
        let idx = i as usize;
        let v = &self.vec[idx];
        let r = usize::from(row);
        // SAFETY: `v.valid_mut_ptr()` covers `r` when non-null.
        if v.valid_mut_ptr().is_null()
            || ((unsafe { opt_slice(v.valid_mut_ptr().cast_const(), (r >> 6) + 1) }[r >> 6] >> (r & 63)) & 1) != 0
        {
            return Ok(ptr::null());
        }
        let at = u32::from(self.granule.slice_off) + u32::from(row);
        if self.table.is_some() { Ok(self.table_payload(idx, at, len)) } else { self.index_payload(idx, at, len) }
    }

    pub(crate) fn tag(&mut self, i: c_int, row: u16) -> Result<u8, SiftError> {
        let idx = i as usize;
        let at = u32::from(self.granule.slice_off) + u32::from(row);
        if self.table.is_some() { Ok(self.table_tag(idx, at)) } else { self.index_tag(idx, at) }
    }
}
