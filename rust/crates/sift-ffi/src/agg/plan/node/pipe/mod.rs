//! Thin C-ABI shim and direct Rust execution driver for `src/agg/pipe.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_vexpr::pipe_ops`.
//!
//! Pure star-join pipeline traversal, bitmask selection, dimension probing,
//! unmatched emission, and vector slot helpers run directly in Rust against
//! `CSiftAggPipe`/`CSiftStarDim` with zero `PG_TRY` on cloned compute threads.
//! Throwing PostgreSQL calls go exclusively through `sift_agg_pipe_pg_host`
//! (`SIFT_HOST_TRY`).

#[cfg(feature = "host-pg")]
pub(crate) mod exports;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_agg_vexpr::pipe_ops::{
    DimMeta, PIPE_MAX_DIMS, PipeHost, PipeMeta, collect_unmatched_rows, count_active,
    fill_active_mask, filter_by_hit, gather_pre_match_rows, mark_kept_extract, mode_only_marks,
    semi_once_filter,
};
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::plan::abi::star::{
    CSiftStarCursor, CSiftStarDim, CSiftStarProbe, SIFT_STAR_MAX_KEYS,
};
use crate::agg::plan::bridge::shells::sift_star_probe;
use crate::agg::plan::join::lookup_found::{
    sift_agg_found_apply, sift_agg_lookup_mark, sift_agg_lookup_unmatched,
};
use crate::agg::plan::star::probe::{sift_star_apply, sift_star_probe_part};
use crate::agg::plan::star::probe_batch::{
    sift_star_cursor_done, sift_star_cursor_free, sift_star_cursor_init, sift_star_expand,
};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec};
use crate::flip5_agg_exec::gather::sift_gather_width;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::{CSiftAggPipe, CSiftAggPipeBatch};
use crate::r3_aex_ffi::pipe_payload::{
    sift_agg_pipe_gather_payload, sift_agg_pipe_null_payload, sift_agg_pipe_pairs_batch,
};

pub(crate) use sift_abi::agg::SAGG_ARG_MAX;
pub(crate) use sift_abi::agg::SAGG_ARG_MIN;
use sift_abi::agg::SAGG_COUNT_STAR;
use sift_abi::agg::SAGG_GEN_PG;
use sift_abi::agg::SAGG_GROUPING;
use sift_abi::agg::SAGG_OSA;

/// Argument/result block for `sift_agg_pipe_pg_host` (`SIFT_HOST_TRY`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPipePgArgs {
    pub pipe: *mut c_void,
    pub ptr_a: *mut c_void,
    pub ptr_b: *mut c_void,
    pub ptr_c: *mut c_void,
    pub i32_a: i32,
    pub i32_b: i32,
    pub u32_a: u32,
    pub flag_a: bool,
}

impl Default for CPipePgArgs {
    fn default() -> Self {
        Self {
            pipe: ptr::null_mut(),
            ptr_a: ptr::null_mut(),
            ptr_b: ptr::null_mut(),
            ptr_c: ptr::null_mut(),
            i32_a: 0,
            i32_b: 0,
            u32_a: 0,
            flag_a: false,
        }
    }
}

const PG_SERIES_BEGIN: u32 = 1;
const PG_SERIES_NEXT: u32 = 2;
const PG_RESID_FILTER_HEAD: u32 = 3;
const PG_RESID_FILTER: u32 = 4;
const PG_GATE_RAISE: u32 = 5;
const PG_GATE_RAISE_JEXPR: u32 = 6;
const PG_THROW_LATE_ROW: u32 = 7;
const PG_THROW_EXISTS_ERR: u32 = 8;
const PG_CHECK_FILTER_RAISES: u32 = 9;
const PG_REACH_GROUPS: u32 = 10;
const PG_EVAL_KEXPR: u32 = 11;
const PG_FINISH_FREE_RESID: u32 = 12;

#[inline]
unsafe fn pipe_level_of_direct(p: *mut CSiftAggPipe, l: c_int) -> *mut CSiftAggPipeBatch {
    // SAFETY: `p` is a valid `CSiftAggPipe` and `l` is in range.
    unsafe {
        let cur = *(*p).lvl.as_ptr().add(l as usize);
        if !cur.is_null() {
            return cur;
        }
        let mut out = ptr::null_mut();
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            crate::r3_aex_ffi::pipe_payload::sift_rs_agg_pipe_level_of(
                p.cast(),
                l,
                &raw mut out,
                eb,
            )
        });
        out.cast()
    }
}

#[inline]
pub(crate) fn stop_dim_of(p: &CSiftAggPipe) -> usize {
    if !p.spec.is_null() {
        // SAFETY: `p.spec` is a valid `CSiftAggSpec`.
        let sp = unsafe { &*p.spec };
        if !sp.ext.is_null() {
            // SAFETY: `sp.ext` is valid when non-null.
            let x = unsafe { &*sp.ext };
            if !x.elem.semi {
                return x.nmain.max(0) as usize;
            }
        }
    }
    p.ndims.max(0) as usize
}

#[inline]
pub(crate) fn agg_kind_reads_col(kind: u32) -> bool {
    kind != SAGG_COUNT_STAR && kind != SAGG_GROUPING
}

#[inline]
pub(crate) fn agg_is_gen(kind: u32) -> bool {
    kind == SAGG_GEN_PG || kind == SAGG_OSA
}

#[inline]
fn update_bs_count(bs: &mut CSiftBatchSel) -> u16 {
    let (active, all) = count_active(&bs.mask, bs.n_raw);
    bs.n_active = active;
    bs.all_active = all;
    bs.has_sel = false;
    active
}

#[inline]
fn call_pg(pipe: *mut CSiftAggPipe, op: u32, a: &mut CPipePgArgs) -> Result<(), SiftError> {
    a.pipe = pipe.cast::<c_void>();
    // SAFETY: `pipe_pg_host_rs` wraps throwing PG operations in `SIFT_HOST_TRY`.
    unsafe { crate::agg_core_b_ffi::pipe_exec::pipe_pg_host_rs(op, a) }
}

pub(crate) struct PipeBridge {
    pipe: *mut CSiftAggPipe,
    allow_pg: bool,
    probes: [CSiftStarProbe; PIPE_MAX_DIMS],
    cursors: [CSiftStarCursor; PIPE_MAX_DIMS],
    series_buf: [u64; 16],
}

impl PipeBridge {
    pub(crate) fn new(pipe: *mut CSiftAggPipe, allow_pg: bool) -> Self {
        let empty_probe = CSiftStarProbe {
            key: [ptr::null(); SIFT_STAR_MAX_KEYS],
            n: 0,
            active: ptr::null(),
        };
        let empty_cur = CSiftStarCursor {
            row: 0,
            chain: 0,
            in_row: false,
            matched: false,
            nhit: 0,
            hit_at: 0,
            hit_cap: 0,
            hit: ptr::null_mut(),
        };
        Self {
            pipe,
            allow_pg,
            probes: [empty_probe; PIPE_MAX_DIMS],
            cursors: [empty_cur; PIPE_MAX_DIMS],
            series_buf: [0u64; 16],
        }
    }

    #[inline]
    fn p(&self) -> &CSiftAggPipe {
        // SAFETY: `self.pipe` is valid for the lifetime of the call.
        unsafe { &*self.pipe }
    }

    #[inline]
    fn p_mut(&mut self) -> &mut CSiftAggPipe {
        // SAFETY: `self.pipe` is valid and exclusively accessed here.
        unsafe { &mut *self.pipe }
    }
}

impl PipeHost for PipeBridge {
    type Err = SiftError;

    fn pipe_meta(&self) -> PipeMeta {
        let p = self.p();
        // SAFETY: `p.spec` is valid on every `SiftAggPipe`.
        let sp = unsafe { &*p.spec };
        // SAFETY: `p.gate` is valid on every `SiftAggPipe`.
        let g = unsafe { &*p.gate };
        let (nmain, elem_semi, probe_empty) = if !sp.ext.is_null() {
            // SAFETY: `sp.ext` is valid when non-null.
            let x = unsafe { &*sp.ext };
            (x.nmain.max(0) as usize, x.elem.semi, x.probe_empty as i32)
        } else {
            (p.ndims.max(0) as usize, false, 0)
        };
        PipeMeta {
            stop_dim: stop_dim_of(p),
            pass_dim: p.pass_dim.max(0) as usize,
            nmain,
            njoined: p.njoined.max(0) as usize,
            row_jexpr: p.row_jexpr,
            pre_mask: p.pre_mask,
            has_series: !p.series_lo.is_null(),
            has_semi_seen: !p.semi_seen.is_null(),
            elem_semi,
            has_gate_raise: !g.raise.is_null(),
            has_gate_reach: !g.reach.is_null(),
            has_gate_raise_jexpr: !g.raise_jexpr.is_null(),
            gate_raise_groups: g.raise_groups,
            gate_groups_col: g.groups_col,
            gate_has_filter_col: !g.filter_col.is_null(),
            gate_has_late_row: !g.late_row.is_null(),
            gate_has_exists_err: !g.exists_err.is_null(),
            gate_exists_stage: g.exists_stage,
            gate_first_join: g.first[0],
            gate_first_col_join: g.first_col[0],
            probe_empty,
            held_mask: p.held,
        }
    }

    fn dim_meta(&self, d: usize) -> DimMeta {
        let p = self.p();
        // SAFETY: `p.spec` is valid.
        let sp = unsafe { &*p.spec };
        // SAFETY: `p.gate` is valid.
        let g = unsafe { &*p.gate };
        let dim = p.dim[d];
        let mut has_kexpr = false;
        let mut ext_mode = 0i32;
        if !sp.ext.is_null() {
            // SAFETY: `sp.ext` is valid when non-null.
            let x = unsafe { &*sp.ext };
            let nk = (x.dim[d].nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS);
            for k in 0..nk {
                if !p.kexpr[d][k].is_null() {
                    has_kexpr = true;
                    break;
                }
            }
            ext_mode = x.dim[d].mode as i32;
        }
        if !dim.is_null() {
            // SAFETY: `dim` is valid when non-null.
            let dr = unsafe { &*dim };
            DimMeta {
                has_dim: true,
                has_found: !p.found[d].is_null(),
                has_lazy: !dr.lazy.is_null(),
                has_matched: !dr.matched.is_null(),
                unique_keys: dr.unique_keys,
                has_kexpr,
                nrows: dr.nrows,
                nnull: dr.nnull,
                nparts: p.nparts[d],
                mode: dr.shape.mode as i32,
                nkeys: dr.shape.nkeys,
                resid_below: p.resid_below[d],
                gate_key_col: g.key_col[d],
                gate_first_on: g.first[d + 1],
                gate_first_col_on: g.first_col[d + 1],
                dim_ptr: dim as usize,
            }
        } else {
            DimMeta {
                has_dim: false,
                has_found: !p.found[d].is_null(),
                has_lazy: false,
                has_matched: false,
                unique_keys: false,
                has_kexpr,
                nrows: 0,
                nnull: 0,
                nparts: p.nparts[d],
                mode: ext_mode,
                nkeys: 0,
                resid_below: p.resid_below[d],
                gate_key_col: g.key_col[d],
                gate_first_on: g.first[d + 1],
                gate_first_col_on: g.first_col[d + 1],
                dim_ptr: 0,
            }
        }
    }

    fn batch_n_active(&self, b: usize) -> u16 {
        // SAFETY: `b` is a valid `CSiftAggPipeBatch` pointer with valid `bs`.
        unsafe { (*(*(b as *const CSiftAggPipeBatch)).bs).n_active }
    }

    fn batch_n_raw(&self, b: usize) -> u16 {
        // SAFETY: `b` is a valid `CSiftAggPipeBatch` pointer with valid `bs`.
        unsafe { (*(*(b as *const CSiftAggPipeBatch)).bs).n_raw }
    }

    fn batch_is_lvl0(&self, b: usize) -> bool {
        b == self.p().lvl[0] as usize
    }

    fn init_lvl0_fact(&mut self, fact: usize, bs: usize) -> Result<usize, Self::Err> {
        let p = self.pipe;
        // SAFETY: `sift_agg_pipe_level_of` returns lvl[0].
        let b = unsafe { pipe_level_of_direct(p, 0) };
        let nfact = self.p().nfact.max(0) as usize;
        // SAFETY: `fact` and `(*b).vec` cover `nfact` entries.
        let (fptrs, dst) = unsafe {
            (
                opt_slice(fact as *const *const CSiftVec, nfact),
                opt_slice_mut((*b).vec, nfact),
            )
        };
        for i in 0..nfact {
            // SAFETY: `fptrs[i]` points to a valid `CSiftVec`.
            dst[i] = unsafe { *fptrs[i] };
        }
        // SAFETY: `b` is a valid writable `CSiftAggPipeBatch`.
        unsafe {
            (*b).bs = bs as *mut CSiftBatchSel;
        }
        Ok(b as usize)
    }

    fn series_begin(&mut self, b: usize) -> Result<usize, Self::Err> {
        let buf = self.series_buf.as_mut_ptr().cast::<c_void>();
        let mut a = CPipePgArgs {
            ptr_a: b as *mut c_void,
            ptr_b: buf,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_SERIES_BEGIN, &mut a)?;
        Ok(buf as usize)
    }

    fn series_next(&mut self, b: usize, cur: usize) -> Result<usize, Self::Err> {
        let mut a = CPipePgArgs {
            ptr_a: b as *mut c_void,
            ptr_b: cur as *mut c_void,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_SERIES_NEXT, &mut a)?;
        Ok(a.ptr_c as usize)
    }

    fn series_end(&mut self, _cur: usize) {}

    fn resid_has(&self, slot: i32) -> bool {
        let resid = self.p().resid;
        if resid.is_null() {
            return false;
        }
        // SAFETY: `resid` is a valid `CSiftAggResid*`.
        unsafe { crate::agg::plan::join::lookup_found::resid_has(resid.cast(), slot) }
    }

    fn resid_filter_head(
        &mut self,
        slot: i32,
        limit: i32,
        b: usize,
        reach_copy_only: bool,
    ) -> Result<u16, Self::Err> {
        let mut a = CPipePgArgs {
            i32_a: slot,
            i32_b: limit,
            ptr_a: b as *mut c_void,
            flag_a: reach_copy_only,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_RESID_FILTER_HEAD, &mut a)?;
        Ok(a.u32_a as u16)
    }

    fn resid_filter(&mut self, slot: i32, b: usize) -> Result<u16, Self::Err> {
        let mut a = CPipePgArgs {
            i32_a: slot,
            ptr_a: b as *mut c_void,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_RESID_FILTER, &mut a)?;
        Ok(a.u32_a as u16)
    }

    fn gate_raise(&mut self, col: i32) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs {
            i32_a: col,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_GATE_RAISE, &mut a)
    }

    fn gate_raise_jexpr(&mut self, b: usize) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs {
            ptr_a: b as *mut c_void,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_GATE_RAISE_JEXPR, &mut a)
    }

    fn throw_late_row(&mut self) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs::default();
        call_pg(self.pipe, PG_THROW_LATE_ROW, &mut a)
    }

    fn throw_exists_err(&mut self) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs::default();
        call_pg(self.pipe, PG_THROW_EXISTS_ERR, &mut a)
    }

    fn semi_once(&mut self, b: usize) -> u16 {
        let p = self.p_mut();
        let slot = p.semi_slot as usize;
        // SAFETY: `b`, `bs`, `vec[slot]`, and `semi_seen` are valid.
        unsafe {
            let batch = &mut *(b as *mut CSiftAggPipeBatch);
            let bs = &mut *batch.bs;
            let row_ptr = (*batch.vec.add(slot)).data.cast::<i64>();
            let rows = opt_slice(row_ptr, bs.n_raw as usize);
            let seen = opt_slice_mut(p.semi_seen, VEC_WORDS);
            let (active, all) = semi_once_filter(&mut bs.mask, bs.n_raw, rows, seen);
            bs.n_active = active;
            bs.all_active = all;
            bs.has_sel = false;
            active
        }
    }

    fn check_filter_raises(&mut self, b: usize) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs {
            ptr_a: b as *mut c_void,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_CHECK_FILTER_RAISES, &mut a)
    }

    fn reach_groups_eval_and_update(&mut self, b: usize, rowwise: bool) -> Result<(), Self::Err> {
        if !self.allow_pg {
            // SAFETY: cloned compute-thread sink is pure and non-throwing.
            unsafe {
                crate::agg_core_b_ffi::pipe_exec::pipe_call_sink_rs(
                    self.pipe,
                    b as *mut CSiftAggPipeBatch,
                );
            }
            return Ok(());
        }
        let mut a = CPipePgArgs {
            ptr_a: b as *mut c_void,
            flag_a: rowwise,
            ..CPipePgArgs::default()
        };
        call_pg(self.pipe, PG_REACH_GROUPS, &mut a)
    }

    fn found_apply(&mut self, d: usize, b: usize) -> u16 {
        let p = self.p();
        // SAFETY: `found[d]`, `b`, `bs`, and `spec->ext` are valid.
        unsafe {
            let batch = &mut *(b as *mut CSiftAggPipeBatch);
            let bs = &mut *batch.bs;
            let fslot = p.fslot[d][0] as usize;
            let found_slot = p.found_slot[d] as usize;
            sift_agg_found_apply(
                p.found[d].cast(),
                batch.vec.add(found_slot),
                batch.vec.add(fslot),
                bs,
            );
            let npay = (*(*p.spec).ext).dim[d].npay.max(0) as usize;
            let pay0 = p.pay_slot[d] as usize;
            let src_vec = *batch.vec.add(fslot);
            for c in 0..npay {
                *batch.vec.add(pay0 + c) = src_vec;
            }
            update_bs_count(bs)
        }
    }

    fn null_payload(&mut self, d: usize, b: usize) {
        let p = self.pipe;
        // SAFETY: `b`, `bs`, and `dim[d]` are valid.
        unsafe {
            let batch = b as *mut CSiftAggPipeBatch;
            let n = u32::from((*(*batch).bs).n_raw);
            sift_agg_pipe_null_payload(p, d as c_int, (*p).dim[d], batch, n);
        }
    }

    fn probe_prepare(&mut self, d: usize, b: usize) -> Result<(usize, u16), Self::Err> {
        let pipe_ptr = self.pipe;
        let dim = self.p().dim[d];
        // SAFETY: `b` and `dim` are valid.
        let (n_raw, mask_ptr, nkeys, nparts, part, vec_base) = unsafe {
            let batch = &*(b as *const CSiftAggPipeBatch);
            let bs = &*batch.bs;
            (
                bs.n_raw,
                bs.mask.as_ptr(),
                ((*dim).shape.nkeys.max(0) as usize).min(SIFT_STAR_MAX_KEYS),
                (*pipe_ptr).nparts[d],
                (*pipe_ptr).part[d],
                batch.vec,
            )
        };
        let mut keys = [ptr::null::<CSiftVec>(); SIFT_STAR_MAX_KEYS];
        for (k, slot) in keys.iter_mut().enumerate().take(nkeys) {
            let kx = self.p().kexpr[d][k];
            if !kx.is_null() {
                let mut a = CPipePgArgs {
                    ptr_a: kx,
                    ptr_b: b as *mut c_void,
                    ..CPipePgArgs::default()
                };
                call_pg(pipe_ptr, PG_EVAL_KEXPR, &mut a)?;
                *slot = a.ptr_c.cast::<CSiftVec>();
            } else {
                let fslot = self.p().fslot[d][k] as usize;
                // SAFETY: `fslot < nslots`.
                *slot = unsafe { vec_base.add(fslot) };
            }
        }
        self.probes[d] = CSiftStarProbe {
            key: keys,
            n: n_raw,
            active: mask_ptr,
        };
        if nparts > 1 {
            let pr_ptr = &self.probes[d] as *const CSiftStarProbe;
            // SAFETY: `bs` and `dim->shape` are valid; `sift_star_probe_part` is pure.
            unsafe {
                let bs = &mut *(*(b as *mut CSiftAggPipeBatch)).bs;
                for r in 0..u32::from(bs.n_raw) {
                    let w = (r >> 6) as usize;
                    let bit = 1u64 << (r & 63);
                    if (bs.mask[w] & bit) != 0
                        && sift_star_probe_part(&(*dim).shape, pr_ptr, r, nparts) != part
                    {
                        bs.mask[w] &= !bit;
                    }
                }
                let active = update_bs_count(bs);
                return Ok((d, active));
            }
        }
        let active = self.batch_n_active(b);
        Ok((d, active))
    }

    fn probe_release(&mut self, _probe_tok: usize) {}

    fn probe_direct(&mut self, d: usize, b: usize, probe_tok: usize, use_pre: bool) -> bool {
        let pipe_ptr = self.pipe;
        // SAFETY: `pipe_ptr`, `b`, `dim`, and `match` are valid.
        unsafe {
            let p = &mut *pipe_ptr;
            let batch = &mut *(b as *mut CSiftAggPipeBatch);
            let bs = &mut *batch.bs;
            let dim = p.dim[d];
            let match_ptr: *const u32 = if use_pre {
                if ptr::eq(batch, p.lvl[0]) {
                    p.pre_match[d]
                } else {
                    let pm = opt_slice(p.pre_match[d], VEC_LEN);
                    let om = opt_slice_mut(p.r#match, bs.n_raw as usize);
                    gather_pre_match_rows(&bs.mask, bs.n_raw, &batch.root_idx, pm, om);
                    p.r#match
                }
            } else {
                p.dim_probes += u64::from(bs.n_active);
                let pr_ptr = &self.probes[probe_tok] as *const CSiftStarProbe;
                sift_star_probe(dim, pr_ptr, p.r#match);
                p.r#match
            };
            sift_star_apply(dim, match_ptr, ptr::null(), bs.n_raw, bs.mask.as_mut_ptr());
            if !(*dim).matched.is_null() {
                sift_agg_lookup_mark(dim, match_ptr, u32::from(bs.n_raw));
            }
            let active = update_bs_count(bs);
            if active == 0 || mode_only_marks((*dim).shape.mode as i32) {
                return false;
            }
            sift_agg_pipe_gather_payload(
                pipe_ptr,
                d as c_int,
                dim,
                batch,
                match_ptr,
                u32::from(bs.n_raw),
            );
            true
        }
    }

    fn expand_begin(&mut self, d: usize, _probe_tok: usize) -> usize {
        let dim = self.p().dim[d];
        // SAFETY: `sift_star_cursor_init` is pure and writes into `self.cursors[d]`.
        unsafe { sift_star_cursor_init(dim, &mut self.cursors[d]) };
        d
    }

    fn expand_next(
        &mut self,
        d: usize,
        b: usize,
        probe_tok: usize,
        cur_tok: usize,
        mark_and_skip: bool,
        out_idx: &mut [u32; VEC_LEN],
    ) -> (u32, usize) {
        let pipe_ptr = self.pipe;
        let dim = self.p().dim[d];
        let pr_ptr = &self.probes[probe_tok] as *const CSiftStarProbe;
        let cur_ptr = &mut self.cursors[cur_tok] as *mut CSiftStarCursor;
        // SAFETY: `dim`, `pr_ptr`, `cur_ptr`, `fact_idx`, and `dim_row` are valid.
        unsafe {
            let p = &*pipe_ptr;
            let pr_n = (*pr_ptr).n;
            while !sift_star_cursor_done(cur_ptr, pr_n) {
                let m = sift_star_expand(
                    dim,
                    pr_ptr,
                    ptr::null(),
                    cur_ptr,
                    p.fact_idx,
                    p.dim_row,
                    VEC_LEN as u32,
                );
                if m == 0 {
                    return (0, 0);
                }
                if mark_and_skip {
                    if !(*dim).matched.is_null() {
                        sift_agg_lookup_mark(dim, p.dim_row, m);
                    }
                    if mode_only_marks((*dim).shape.mode as i32) {
                        continue;
                    }
                }
                let fidx = opt_slice(p.fact_idx, m as usize);
                for (dst, &src) in out_idx.iter_mut().zip(fidx.iter()) {
                    *dst = u32::from(src);
                }
                let nb = sift_agg_pipe_pairs_batch(
                    pipe_ptr,
                    d as c_int,
                    b as *const CSiftAggPipeBatch,
                    out_idx.as_ptr(),
                    p.dim_row,
                    m,
                );
                return (m, nb as usize);
            }
        }
        (0, 0)
    }

    fn expand_end(&mut self, cur_tok: usize) {
        // SAFETY: `sift_star_cursor_free` is pure and safe on an initialized cursor.
        unsafe { sift_star_cursor_free(&mut self.cursors[cur_tok]) };
    }

    fn expand_on_record_hits(
        &mut self,
        d: usize,
        nb: usize,
        m: u32,
        idx: &[u32],
        hit: &mut [u8],
        mark_matched: bool,
    ) {
        let p = self.p();
        // SAFETY: `nb->own.mask`, `dim_row`, and `match` are valid for `m` items.
        unsafe {
            let batch = &*(nb as *const CSiftAggPipeBatch);
            let mask = &batch.own.mask;
            for (i, &r) in idx.iter().enumerate().take(m as usize) {
                let bit = ((mask[i >> 6] >> (i & 63)) & 1) as u8;
                if (r as usize) < hit.len() {
                    hit[r as usize] |= bit;
                }
            }
            if mark_matched {
                let dr = opt_slice(p.dim_row, m as usize);
                let om = opt_slice_mut(p.r#match, m as usize);
                mark_kept_extract(mask, dr, om);
                sift_agg_lookup_mark(p.dim[d], p.r#match, m);
            }
        }
    }

    fn expand_on_filter_rows(&mut self, b: usize, _n: u32, hit: &[u8], want: bool) -> u16 {
        // SAFETY: `b->bs` is valid.
        unsafe {
            let bs = &mut *(*(b as *mut CSiftAggPipeBatch)).bs;
            let (active, all) = filter_by_hit(&mut bs.mask, bs.n_raw, hit, want);
            bs.n_active = active;
            bs.all_active = all;
            bs.has_sel = false;
            active
        }
    }

    fn expand_on_unmatched_batch(
        &mut self,
        d: usize,
        b: usize,
        probe_tok: usize,
        hit: &[u8],
    ) -> usize {
        let pr = &self.probes[probe_tok];
        // SAFETY: `pr.active` covers `VEC_WORDS`.
        let active = unsafe { opt_slice(pr.active, VEC_WORDS) };
        let mut idx = Vec::new();
        collect_unmatched_rows(active, u32::from(pr.n), hit, &mut idx);
        if idx.is_empty() {
            return 0;
        }
        let none = vec![0u32; idx.len()];
        // SAFETY: `idx` and `none` have equal length `idx.len()`.
        let nb = unsafe {
            sift_agg_pipe_pairs_batch(
                self.pipe,
                d as c_int,
                b as *const CSiftAggPipeBatch,
                idx.as_ptr(),
                none.as_ptr(),
                idx.len() as u32,
            )
        };
        nb as usize
    }

    fn unmatched_next(&mut self, d: usize, dim_ptr: usize, next_pos: &mut u32) -> usize {
        let pipe_ptr = self.pipe;
        let dim = dim_ptr as *const CSiftStarDim;
        // SAFETY: `dim`, `p->dim_row`, and `nb` buffers are valid.
        unsafe {
            let p = &*pipe_ptr;
            let m = sift_agg_lookup_unmatched(dim, next_pos, p.dim_row, VEC_LEN as u32);
            if m == 0 {
                return 0;
            }
            let nb = pipe_level_of_direct(pipe_ptr, (d + 1) as c_int);
            let pay_d = p.pay_slot[d].max(0) as usize;
            let types = opt_slice(p.r#type, pay_d);
            for (s, &ty) in types.iter().enumerate() {
                let valid = (*nb).valid.add(s * VEC_WORDS);
                ptr::write_bytes(valid, 0, VEC_WORDS);
                let data_ptr = *(*nb).data.add(s);
                let w = sift_gather_width(ty);
                ptr::write_bytes(data_ptr, 0, VEC_LEN * w);
                *(*nb).vec.add(s) = CSiftVec {
                    data: data_ptr.cast::<c_void>(),
                    valid,
                    nan: ptr::null_mut(),
                    sel: ptr::null_mut(),
                    dict: ptr::null(),
                    len: m as u16,
                    all_valid: false,
                    dense: true,
                    r#type: ty,
                    scale: 0,
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                };
            }
            sift_agg_pipe_gather_payload(pipe_ptr, d as c_int, dim, nb, p.dim_row, m);
            fill_active_mask(&mut (*nb).own.mask, m);
            (*nb).own.n_raw = m as u16;
            (*nb).own.n_active = m as u16;
            (*nb).own.all_active = true;
            (*nb).own.has_sel = false;
            nb as usize
        }
    }

    fn finish_free_resid(&mut self) -> Result<(), Self::Err> {
        let mut a = CPipePgArgs::default();
        call_pg(self.pipe, PG_FINISH_FREE_RESID, &mut a)
    }
}

pub use crate::agg::plan::node::pipe::exports::*;
