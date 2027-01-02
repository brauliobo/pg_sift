use crate::common::call_eb;
use crate::consts::{SIFT_GVIS_HEAP, SIFT_PF_WINDOW_GRANULES};
use crate::leaf::pg::{
    SIFT_PAR_PART_L0_SLAB, pdel_may_hit, sift_f2as_pg_cache_stats_pop, sift_f2as_pg_cache_stats_push,
    sift_f2as_pg_call_gran_sink, sift_f2as_pg_call_void_cb, sift_f2as_pg_cdi_changes, sift_f2as_pg_cdi_snapshot_map,
    sift_f2as_pg_col_rel, sift_f2as_pg_dv_granule, sift_f2as_pg_err_raise, sift_f2as_pg_f2_rel,
    sift_f2as_pg_par_ref_unpack, sift_f2as_pg_pending_head, sift_f2as_pg_pin_aux, sift_f2as_pg_pin_open,
    sift_f2as_pg_prefetch_cols, sift_f2as_pg_stage_plan_init,
};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPartDescHead};
use crate::scan::fill::scan::CSiftParPartRef;
use crate::sink::pull::Pull;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT};
use sift_abi::{HostPendingIndex, HostRel};
use sift_f2_agg::scan::PrefetchSpans;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::abi::granule::CZone;
use sift_pg_f2_storage::storage::abi::structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::part::pull_prune::{
    sift_f2_pull_prune_range, sift_rs_f2_pull_prune_all, sift_rs_f2_pull_prune_begin, sift_rs_f2_pull_prune_next,
    sift_rs_f2_pull_prune_open, sift_rs_f2_pull_prune_pred_all,
};
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::types::CSiftPlanSnapshot;

pub fn plan_next_entry(plan: Option<&CSiftPlanSnapshot>, ent: c_int) -> Option<(&CSiftPlanSnapshot, usize)> {
    plan.filter(|p| ent >= 0 && (ent as usize) < p.npartitions()).map(|p| (p, ent as usize))
}

#[inline]
pub(crate) fn pull_col_schema(rel: &HostRel) -> Result<*const SiftColSchema, SiftError> {
    // SAFETY: `rel` is a live relation.
    unsafe {
        let cr = call_eb(|eb| sift_f2as_pg_col_rel(rel.as_ptr(), false, ptr::null_mut(), eb))?;
        if cr.is_null() {
            return Ok(ptr::null());
        }
        let cr_ref = &*cr.cast::<crate::scan::batch::bridge::CSiftColRelPrefix>();
        Ok(cr_ref.schema.cast())
    }
}

impl Pull {
    pub(crate) fn begin_index(
        &mut self,
        units_only: bool,
        staged_in: Option<&HostPendingIndex>,
    ) -> Result<(), SiftError> {
        // SAFETY: `self.rel` is a live index relation and `self` is already at its final address.
        unsafe {
            let f = call_eb(|eb| sift_f2as_pg_f2_rel(self.rel, eb))?;
            if f.is_null() {
                return Ok(());
            }
            let f_ref = &*f;
            self.kinds = f_ref.kinds().as_ptr().cast();
            self.key_leaf = if f_ref.key_leaf().is_empty() { ptr::null() } else { f_ref.key_leaf().as_ptr() };
            sift_rs_f2_pull_prune_begin(
                &mut *ptr::from_mut(&mut self.prune).cast(),
                &*self.rel,
                &*ptr::from_ref(&self.spec).cast(),
            )?;
            if units_only {
                self.place.staged_px = staged_in.map_or(core::ptr::null_mut(), |h| h.as_ptr());
                self.place.plan = ptr::null();
            } else {
                let mut staged_px = ptr::null();
                let mut plan = ptr::null();
                call_eb(|eb| {
                    sift_f2as_pg_stage_plan_init(self.rel, self.snap, self.cx.raw(), &mut staged_px, &mut plan, eb);
                })?;
                self.place.staged_px = staged_px.cast();
                self.place.plan = plan.cast();
            }
            Ok(())
        }
    }

    pub(crate) fn mark_spec_col_mask_leaves(&self, want: &mut [bool]) {
        let ncols = want.len();
        for col in self.columns.iter() {
            let leaf = col.spec.leaf;
            if leaf >= 0 && (leaf as usize) < ncols {
                want[leaf as usize] = true;
            }
        }
        for mask in self.masks.iter() {
            let leaf = mask.spec.leaf;
            if leaf >= 0 && (leaf as usize) < ncols {
                want[leaf as usize] = true;
            }
        }
    }

    pub(crate) fn advance_part_gen(&self) -> Option<u64> {
        if !self.place.has_entry {
            return None;
        }
        // SAFETY: `entry.parts` holds `entry.nparts` descriptors for the current partition entry.
        let parts = unsafe { opt_slice(self.place.entry.parts, self.place.entry.nparts) };
        parts.get(self.place.entry.next_part).map(|pt| pt.part_gen)
    }

    pub(crate) fn advance_entry(&self) -> Option<(&CSiftPlanSnapshot, usize)> {
        // SAFETY: `plan` is either null or a valid `CSiftPlanSnapshot` owned by `cx`.
        plan_next_entry(unsafe { self.place.plan.as_ref() }, self.place.next_entry)
    }

    fn load_pending_head(&self, part_id: u64, pd_head: u32) -> Result<*const HostPendingIndex, SiftError> {
        // SAFETY: switches to `entry_cx` for the duration of `sift_f2as_pg_pending_head`.
        unsafe {
            let _mcxt = self.entry_cx.switch();
            let px = call_eb(|eb| {
                sift_f2as_pg_pending_head(self.rel, part_id, pd_head, self.snap, self.place.staged_px.cast(), eb)
            })?;
            Ok(px)
        }
    }

    pub(crate) fn begin_entry(&mut self, plan: &CSiftPlanSnapshot, ent: usize) -> Result<(), SiftError> {
        unsafe {
            // SAFETY: `entry_cx` allocations belong only to the previous partition entry.
            self.entry_cx.reset()?;
            // SAFETY: `ent < plan.npartitions` was checked by `plan_next_entry`.
            let (head, tail) = {
                let parts_arr = plan.partitions().as_ptr().cast::<CSiftPartitionEntry>();
                let tails_arr = plan.tails().as_ptr().cast::<CSiftPartTailView>();
                (opt_slice(parts_arr, ent + 1)[ent], opt_slice(tails_arr, ent + 1)[ent])
            };
            let l0_head = tail.l0_head;
            let px = self.load_pending_head(head.part_id, tail.pd_head)?;
            self.place.has_entry = true;
            self.place.entry.head = head;
            self.place.entry.tail = tail;
            self.place.entry.manifest_version = plan.manifest_version;
            let parts = plan.parts_vec(&*self.rel, ent)?;
            self.place.entry.parts = self.entry_cx.dup_slice(&parts)?;
            self.place.entry.nparts = parts.len();
            self.place.entry.next_part = 0;
            self.place.entry.px = px;
            self.place.slab_pending = !self.spec.skip_slabs && l0_head != u32::MAX;
            self.place.next_entry = (ent + 1) as c_int;
            Ok(())
        }
    }

    pub(crate) fn begin_part(&mut self) -> Result<(), SiftError> {
        self.release_pin()?;
        // SAFETY: `part_cx` allocations belong only to the previous part.
        self.part_cx.reset()?;
        // SAFETY: `part_cx` is live; cache stats are copied out and back via a stack local.
        unsafe {
            let _mcxt = self.part_cx.switch();
            let mut cache_stats = self.stats.cache;
            let prev_cache = sift_f2as_pg_cache_stats_push(&mut cache_stats);
            let res = (|| -> Result<bool, SiftError> {
                let pi = self.place.entry.next_part;
                self.place.entry.next_part = pi + 1;
                let pd_ref = &opt_slice(self.place.entry.parts, pi + 1)[pi];
                let pd = ptr::from_ref(pd_ref);
                self.place.pd = pd;
                let part_id = self.place.entry.head.part_id as u32;
                let pin = call_eb(|eb| sift_f2as_pg_pin_open(self.rel, pd, part_id, true, true, eb))?;
                if pin.is_null() {
                    self.place.reading = false;
                    self.place.part = ptr::null_mut();
                    return Ok(false);
                }
                self.place.pin = pin;
                let pin_ref = &*pin;
                let (part, dir) = (pin_ref.part_ptr(), pin_ref.granules().as_ptr());
                self.place.part = part;
                self.place.reading = !part.is_null();
                self.place.dir = dir;
                let dv = if pd_ref.dv_blk != u32::MAX {
                    call_eb(|eb| sift_f2as_pg_pin_aux(self.rel, pin, 0, 0, eb))?
                } else {
                    ptr::null()
                };
                let tix = if !self.place.entry.px.is_null() {
                    let t = call_eb(|eb| sift_f2as_pg_pin_aux(self.rel, pin, 2, 0, eb))?;
                    if t.is_null() {
                        let pgen = (*part).hdr().part_gen;
                        call_eb(|eb| {
                            sift_f2as_pg_err_raise(
                                1,
                                self.rel,
                                pgen,
                                c"The part has no usable TID index.".as_ptr(),
                                c"".as_ptr(),
                                eb,
                            );
                        })?;
                        return Ok(false);
                    }
                    t
                } else {
                    ptr::null()
                };
                let cd = call_eb(|eb| {
                    sift_f2as_pg_cdi_snapshot_map(
                        &*self.rel,
                        &self.place.entry.head,
                        Some(&self.place.entry.tail),
                        self.place.entry.manifest_version,
                        &mut *part,
                        &mut self.xids,
                        eb,
                    )
                })?;
                self.place.dv = dv.cast();
                self.place.tix = tix.cast();
                self.place.cd = cd;
                sift_rs_f2_pull_prune_open(
                    &mut *ptr::from_mut(&mut self.prune).cast(),
                    &*self.rel,
                    &mut *pin.cast(),
                    cd.cast::<sift_abi::handles::SiftColDeltaPartMap>().as_ref(),
                    &mut *ptr::from_mut(&mut self.stats).cast(),
                )?;
                Ok(true)
            })();
            sift_f2as_pg_cache_stats_pop(prev_cache);
            self.stats.cache = cache_stats;
            drop(_mcxt);
            if res? {
                self.place.reset_ahead();
            }
            Ok(())
        }
    }

    pub(crate) fn set_unit(&mut self, part_ref: &CSiftParPartRef, first: u32, n: u32) -> Result<(), SiftError> {
        let same_entry = self.place.has_entry && self.place.entry.head.part_id == part_ref.part_id;
        let (head, tail) = sift_f2as_pg_par_ref_unpack(part_ref);
        self.place.has_entry = true;
        self.place.entry.head = head;
        self.place.entry.tail = tail;
        self.place.entry.manifest_version = part_ref.manifest_ver;
        if !same_entry {
            // SAFETY: switching partition entry; previous `entry_cx` allocations are dead.
            self.entry_cx.reset()?;
            let px = self.load_pending_head(head.part_id, tail.pd_head)?;
            self.place.entry.px = px;
            self.place.unit_open = false;
        }
        let slab_pending = (part_ref.hdr.flags & SIFT_PAR_PART_L0_SLAB) != 0;
        self.place.reading = false;
        self.place.slab_pending = slab_pending;
        self.place.entry.parts = self.place.unit_desc;
        self.place.entry.nparts = 1;
        self.place.entry.next_part = 1;
        if !slab_pending {
            // SAFETY: `unit_desc` was allocated once in `cx` and `part_ref.desc` has the same layout as `CSiftPartDesc`.
            unsafe {
                let ref_desc = *ptr::from_ref(&part_ref.desc).cast::<CSiftPartDesc>();
                let cur_gen = (*self.place.unit_desc).part_gen;
                if !self.place.unit_open || cur_gen != ref_desc.part_gen {
                    *self.place.unit_desc = ref_desc;
                    self.place.entry.next_part = 0;
                    self.begin_part()?;
                    self.place.unit_open = self.place.reading;
                }
                self.place.reading = self.place.unit_open;
                sift_f2_pull_prune_range(
                    &mut *ptr::from_mut(&mut self.prune).cast(),
                    part_ref.g_base + first,
                    part_ref.g_base + first + n,
                );
            }
            self.place.reset_ahead();
        }
        Ok(())
    }

    fn granule_answered(&self, g: u32) -> Result<bool, SiftError> {
        let Some(gran_sink) = self.spec.gran_sink else {
            return Ok(false);
        };
        // SAFETY: `self.place` has an open part with valid `dir`, `cd`, `dv`, `tix`, `prune`.
        unsafe {
            let dg = self.place.dv.as_ref().map_or(ptr::null(), |dv| sift_f2as_pg_dv_granule(dv, g));
            let prune = &self.prune;
            let np = prune.npred.max(0) as usize;
            let mut zones_vec: Vec<*const SiftZone> = Vec::new();
            let mut excs_vec: Vec<bool> = Vec::new();
            if np > 0 && !prune.zones.is_null() {
                zones_vec.resize(np, ptr::null());
                excs_vec.resize(np, false);
                let preds_sl = opt_slice(prune.pred, np);
                let zones_ptr: *const *const CZone = prune.zones.cast();
                let zones_sl = opt_slice(zones_ptr, np);
                for k in 0..np {
                    let (col, zk) = (preds_sl[k].col, zones_sl[k]);
                    zones_vec[k] = if !zk.is_null() {
                        ptr::from_ref(&opt_slice(zk, g as usize + 1)[g as usize]).cast()
                    } else {
                        ptr::null()
                    };
                    let has_exc = prune.nexc > 0 && sift_f2_exc_has(prune.exc, prune.nexc, g, col);
                    let has_pat = prune.npatch > 0 && sift_f2_exc_has(prune.patch, prune.npatch, g, col);
                    excs_vec[k] = has_exc || has_pat;
                }
            }
            let schema = pull_col_schema(&*self.rel)?;
            let px = self.place.entry.px;
            let pend_hit = !px.is_null()
                && !self.place.tix.is_null()
                && pdel_may_hit(px, ptr::from_ref(&opt_slice(self.place.tix, g as usize + 1)[g as usize]));
            let rows_pass = sift_rs_f2_pull_prune_all(&*ptr::from_ref(&self.prune).cast(), g)?;
            let offer = GranuleOffer::new(CSiftF2GranOffer {
                rel: self.rel,
                part: self.place.part.cast(),
                desc: self.place.pd.cast::<CSiftPartDescHead>(),
                schema,
                g,
                gd: ptr::from_ref(&opt_slice(self.place.dir, g as usize + 1)[g as usize]),
                dead: dg,
                snap: self.snap.cast(),
                preds: prune.pred.cast::<SiftColPred>(),
                psets: ptr::null_mut(),
                npreds: prune.npred,
                decided: ptr::null(),
                zones: if zones_vec.is_empty() { ptr::null() } else { zones_vec.as_ptr() },
                exceptions: if excs_vec.is_empty() { ptr::null() } else { excs_vec.as_ptr() },
                pend_hit,
                patch: sift_f2as_pg_cdi_changes(self.place.cd, g).cast(),
                patch_attno: ptr::null(),
                px,
                vis: SIFT_GVIS_HEAP as u32,
                phys: ptr::null(),
                rows_pass,
            });
            call_eb(|eb| sift_f2as_pg_call_gran_sink((gran_sink as *const u8).cast(), self.spec.gran_arg, &offer, eb))
        }
    }

    fn read_ahead_prefetch(&self, spans: &[[u32; 2]]) -> Result<u64, SiftError> {
        // SAFETY: `self.place.part` and `self.place.dir` are live for the open part.
        unsafe {
            let part_ref = &*self.place.part;
            let ncols = part_ref.hdr().ncols.max(1) as usize;
            let mut want = vec![false; ncols];
            let npred = self.prune.npred;
            if npred > 0 {
                let schema = pull_col_schema(&*self.rel)?;
                if schema.is_null() {
                    return Ok(0);
                }
                let cols = (*schema).cols_ptr();
                let ahead_sl = &self.place.ahead[..self.place.ahead_n];
                let mut have_narrow = false;
                let np = npred as usize;
                let preds_sl = opt_slice(self.prune.pred, np);
                let mut all_pred = vec![true; np];
                for k in 0..np {
                    let col = preds_sl[k].col;
                    let st = opt_slice(cols, (col as usize) + 1)[col as usize].store;
                    let mut all = true;
                    for &g in ahead_sl {
                        if !sift_rs_f2_pull_prune_pred_all(&*ptr::from_ref(&self.prune).cast(), g, k as c_int)? {
                            all = false;
                            break;
                        }
                    }
                    all_pred[k] = all;
                    if (st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8) && !all {
                        have_narrow = true;
                    }
                }
                for k in 0..np {
                    let col = preds_sl[k].col;
                    let st = opt_slice(cols, (col as usize) + 1)[col as usize].store;
                    let is_narrow = st == SIFT_COLS_INT || st == SIFT_COLS_F4 || st == SIFT_COLS_F8;
                    if (have_narrow && !is_narrow) || all_pred[k] {
                        continue;
                    }
                    if col >= 0 && (col as usize) < ncols {
                        want[col as usize] = true;
                    }
                }
            } else {
                self.mark_spec_col_mask_leaves(&mut want);
                for gr in self.groups.iter() {
                    let sg = &gr.spec;
                    if sg.leaf >= 0 && (sg.leaf as usize) < ncols {
                        want[sg.leaf as usize] = true;
                    }
                    if sg.image == 0 {
                        for c in 0..sg.nchild.max(0) as usize {
                            let lf = sg.child[c].leaf;
                            if lf >= 0 && (lf as usize) < ncols {
                                want[lf as usize] = true;
                            }
                        }
                    }
                }
            }
            call_eb(|eb| {
                sift_f2as_pg_prefetch_cols(
                    self.rel,
                    self.place.part,
                    self.place.dir,
                    spans,
                    spans.len() as c_int,
                    want.as_ptr(),
                    true,
                    eb,
                )
            })
        }
    }

    pub(crate) fn next_granule(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.spec.gran_bail` is either null or a valid bool pointer; `self.prune` is open.
        unsafe {
            if self.place.ahead_at == self.place.ahead_n {
                self.place.reset_ahead();
                while self.place.ahead_n < SIFT_PF_WINDOW_GRANULES {
                    let prune = &mut *ptr::from_mut(&mut self.prune).cast();
                    let stats = &mut *ptr::from_mut(&mut self.stats).cast();
                    let Some(g) = sift_rs_f2_pull_prune_next(prune, stats)? else {
                        break;
                    };
                    if !self.granule_answered(g)? {
                        let idx = self.place.ahead_n;
                        self.place.ahead[idx] = g;
                        self.place.ahead_n = idx + 1;
                    }
                    if !self.spec.gran_bail.is_null() && *self.spec.gran_bail {
                        return Ok(false);
                    }
                }
                if self.spec.gran_flush.is_some() {
                    call_eb(|eb| sift_f2as_pg_call_void_cb(self.spec.gran_flush, self.spec.gran_arg, eb))?;
                }
                if !self.spec.gran_bail.is_null() && *self.spec.gran_bail {
                    return Ok(false);
                }
                if self.place.ahead_n == 0 {
                    return Ok(false);
                }
                let mut spans = PrefetchSpans::<SIFT_PF_WINDOW_GRANULES>::new();
                for &gran in &self.place.ahead[..self.place.ahead_n] {
                    spans.push(gran);
                }
                let pf_blks = self.read_ahead_prefetch(&spans.spans[..spans.len])?;
                if pf_blks > 0 {
                    self.stats.aio_batches += 1;
                    self.stats.aio_blocks += pf_blks as i64;
                }
            }
            let idx = self.place.ahead_at;
            self.place.ahead_at = idx + 1;
            self.granule.g = self.place.ahead[idx];
            Ok(true)
        }
    }
}
