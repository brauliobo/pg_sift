use crate::common::call_eb;
use crate::leaf::pg::{
    sift_f2as_pg_gran_read, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_vec_cursor_decode, sift_f2as_pg_vec_cursor_open,
};
use crate::leaf::pg_req::try_pg_or;
use crate::sink::cells::vec_cell_size;
use crate::sink::pull::{Pull, SinkCells};
use core::ffi::c_int;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_f2_agg::scan::{SIFT_COLTAG_JNULL, elem_kind_val, poison_parents_from_exc};
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec, CSiftVecParts, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_plan::plan::unnest::cursor::unnest_int_cells;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_col::gran::{chunk_api::sift_granule_str_codes, tramps::sift_granule_str_codes_runs};
use sift_vec::{VEC_ALIGN, VEC_LEN, VEC_PAD, VEC_WORDS};

/// Builds ascending element runs `[lo, hi)` covered by live parent rows.
/// Returns `(nruns, every_elem)`.
pub(crate) fn elem_runs(
    offsets: &[u32],
    live: &[u64],
    n: u32,
    n_elems: u32,
    out: &mut [MaybeUninit<[u32; 2]>],
) -> (usize, bool) {
    let mut k = 0usize;
    let mut prev_hi = 0u32;
    let mut first_lo = 0u32;
    for r in 0..(n as usize) {
        let bit = (live[r >> 6] >> (r & 63)) & 1;
        let (o0, o1) = (offsets[r], offsets[r + 1]);
        if bit == 0 || o0 == o1 {
            continue;
        }
        if k > 0 && prev_hi == o0 {
            // SAFETY: `out[k - 1]` was initialized in an earlier iteration.
            unsafe { (*out[k - 1].as_mut_ptr())[1] = o1 };
            prev_hi = o1;
        } else {
            if k == 0 {
                first_lo = o0;
            }
            out[k].write([o0, o1]);
            k += 1;
            prev_hi = o1;
        }
    }
    (k, k == 1 && first_lo == 0 && prev_hi == n_elems)
}

impl Pull {
    pub(crate) fn child_ints(&mut self, g: usize, c: usize) {
        let pc = self.groups[g].spec.child[c];
        if pc.int_bits > 0 {
            self.groups[g].child_type[c] = SVEC_I64;
        }
        if pc.int_bits > 0 || pc.null_raises {
            let gr = &self.groups[g];
            let (np, ne) = (gr.lay.n_parents as usize, gr.lay.n_elems as usize);
            let pwords = gr.lay.n_parents.div_ceil(64) as usize;
            let ewords = gr.lay.n_elems.div_ceil(64) as usize;
            // SAFETY: `lay.offsets`, `child_data`, `child_valid`, and `poison` cover `np` parents and `ne` elements.
            unsafe {
                let offsets = opt_slice(gr.lay.offsets, np + 1);
                let cells_ptr: *mut u64 = gr.child_data[c].cast();
                let cells = opt_slice_mut(cells_ptr, ne);
                let valid = (!gr.child_valid[c].is_null()).then(|| opt_slice(gr.child_valid[c], ewords));
                let poison = opt_slice_mut(self.granule.poison, pwords);
                unnest_int_cells(offsets, c_int::from(pc.int_bits), pc.null_raises, cells, valid, poison);
            }
        }
    }

    pub(crate) fn empty_children(&mut self, g: usize) -> Result<(), SiftError> {
        let nchild = self.groups[g].spec.nchild.max(0) as usize;
        for c in 0..nchild {
            let pc = self.groups[g].spec.child[c];
            let data = self.gran_cx.alloc_aligned(VEC_PAD, VEC_ALIGN, true)?;
            let valid = self.gran_cx.alloc_zeroed::<u64>(1)?;
            let gr = &mut self.groups[g];
            gr.child_dict[c] = ptr::null_mut();
            gr.child_type[c] = if pc.kind || pc.int_bits > 0 {
                SVEC_I64
            } else if pc.vec_type == SVEC_DICT32 {
                SVEC_STRVIEW
            } else {
                pc.vec_type
            };
            gr.child_data[c] = data.cast();
            gr.child_valid[c] = valid;
        }
        Ok(())
    }

    fn decode_child_codes(&mut self, g: usize, c: usize) -> Result<bool, SiftError> {
        let leaf = self.groups[g].spec.child[c].leaf;
        if !self.child_can_dict(leaf) {
            return Ok(false);
        }
        let n = self.groups[g].n_elems;
        let every = self.groups[g].every_elem;
        let runs_ptr = self.groups[g].runs;
        let nruns = self.groups[g].nruns;
        let mut run_elems = 0u32;
        if !every {
            // SAFETY: `runs_ptr` holds `nruns` `[u32; 2]` pairs.
            for &run in unsafe { opt_slice(runs_ptr, nruns) } {
                run_elems = run_elems.saturating_add(run[1].saturating_sub(run[0]));
            }
        }
        let code_bytes = ((n as usize) * size_of::<u32>()).max(1) + VEC_PAD;
        let codes = self.gran_cx.alloc_aligned(code_bytes, VEC_ALIGN, true)?.cast::<u32>();
        let dict = self.gran_cx.alloc_zeroed::<CSiftGranuleDict>(1)?;
        let vwords = (n as usize).div_ceil(64) + 1;
        let valid = self.gran_cx.alloc_zeroed::<u64>(vwords)?;
        let gcx_gen = self.granule.gcx_gen;
        // SAFETY: `granule.view` is open and `codes`, `valid`, `dict` are freshly allocated in `gran_cx`.
        unsafe {
            let gv = ptr::from_mut(&mut self.granule.view).cast();
            if !every && run_elems.saturating_mul(2) < n {
                if !call_eb(|eb| {
                    try_pg_or(eb, false, || {
                        sift_granule_str_codes_runs(
                            &*gv,
                            leaf,
                            opt_slice(runs_ptr, nruns),
                            opt_slice_mut(codes, n as usize),
                            opt_slice_mut(valid, vwords),
                            &mut *dict.cast(),
                        )
                    })
                })? {
                    return Ok(false);
                }
                (*dict).gcx_gen = gcx_gen;
                let gr = &mut self.groups[g];
                (gr.child_valid[c], gr.child_data[c], gr.child_dict[c], gr.child_type[c]) =
                    (valid, codes.cast(), dict, SVEC_DICT32);
                self.stats.child_dict_sparse += 1;
                return Ok(true);
            }
            let isnull = self.gran_cx.alloc_uninit::<bool>((n as usize).max(1))?.cast::<bool>();
            if !call_eb(|eb| try_pg_or(eb, false, || sift_granule_str_codes(gv, leaf, codes, isnull, dict.cast())))? {
                return Ok(false);
            }
            (*dict).gcx_gen = gcx_gen;
            let valid_sl = opt_slice_mut(valid, vwords);
            for (e, &is_null) in opt_slice(isnull, n as usize).iter().enumerate() {
                if !is_null {
                    valid_sl[e >> 6] |= 1u64 << (e & 63);
                }
            }
            let gr = &mut self.groups[g];
            (gr.child_valid[c], gr.child_data[c], gr.child_dict[c], gr.child_type[c]) =
                (valid, codes.cast(), dict, SVEC_DICT32);
            Ok(true)
        }
    }

    fn decode_child_vec(&mut self, g: usize, c: usize, vtype: u32) -> Result<(), SiftError> {
        let child_spec = self.groups[g].spec.child[c];
        let es = vec_cell_size(vtype);
        let n = self.groups[g].n_elems as usize;
        let vwords = n.div_ceil(64) + 1;
        let tmp_cells = SinkCells::alloc(&self.gran_cx, VEC_LEN, es, false)?;
        let mut out_cells = SinkCells::alloc(&self.gran_cx, n, es, false)?;
        let out_valid = self.gran_cx.alloc_zeroed::<u64>(vwords)?;
        let (nruns, runs_ptr, lay) = {
            let gr = &mut self.groups[g];
            gr.child_data[c] = out_cells.as_ptr().cast();
            gr.child_valid[c] = out_valid;
            gr.child_type[c] = vtype;
            (gr.nruns, gr.runs, gr.lay)
        };
        let mut filled = 0usize;
        let mut tv = [0u64; VEC_WORDS];
        // SAFETY: `tmp_cells` and `tv` live for the duration of this function.
        let mut tmp = unsafe {
            CSiftVec::from_parts(CSiftVecParts {
                data: tmp_cells.as_ptr().cast(),
                valid: tv.as_mut_ptr(),
                nan: ptr::null(),
                len: 0,
                all_valid: false,
                dense: false,
                sel: ptr::null_mut(),
                r#type: vtype,
                scale: child_spec.scale,
                dict: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            })
        }?;
        if nruns > 0 {
            let cur_idx = self.nchild_cur;
            self.nchild_cur = cur_idx + 1;
            let ccur = ptr::from_mut(&mut self.child_cursors[cur_idx]);
            // SAFETY: `granule.view` is open and `ccur` is a dedicated slot in `child_cursors`.
            unsafe {
                call_eb(|eb| {
                    sift_f2as_pg_vec_cursor_open(
                        ptr::from_mut(&mut self.granule.view).cast(),
                        ptr::null_mut(),
                        child_spec.leaf,
                        vtype,
                        ccur.cast(),
                        false,
                        eb,
                    );
                })?;
                let pwords = (self.granule.n as usize).div_ceil(64) + 1;
                let valid_sl = opt_slice_mut(out_valid, vwords);
                for (k, &run) in opt_slice(runs_ptr, nruns).iter().enumerate() {
                    let gap = (run[0] as usize).saturating_sub(filled) * es;
                    if gap > 0 {
                        out_cells.bytes_mut()[filled * es..filled * es + gap].fill(0);
                    }
                    filled = filled.max(run[1] as usize);
                    for at in (run[0]..run[1]).step_by(VEC_LEN) {
                        let cnt = (run[1] - at).min(VEC_LEN as u32) as u16;
                        let mut exc_mask = ptr::null();
                        call_eb(|eb| {
                            sift_f2as_pg_vec_cursor_decode(
                                ccur.cast(),
                                at,
                                cnt,
                                &mut tmp,
                                &mut exc_mask,
                                ptr::null_mut(),
                                eb,
                            );
                        })?;
                        if !exc_mask.is_null() && k == 0 && at == run[0] {
                            let offs = opt_slice(lay.offsets, (lay.n_parents as usize) + 1);
                            let em = opt_slice(exc_mask, n.div_ceil(64));
                            let pm = opt_slice_mut(self.granule.poison, pwords);
                            poison_parents_from_exc(offs, lay.n_parents, em, n as u32, pm);
                        }
                        copy_opt(
                            tmp.data_mut_ptr().cast::<u8>(),
                            out_cells.as_ptr().add((at as usize) * es),
                            usize::from(cnt) * es,
                        );
                        for i in 0..usize::from(cnt) {
                            let is_ok = tmp.all_valid || ((tv[i >> 6] >> (i & 63)) & 1) != 0;
                            if is_ok {
                                let dst_i = (at as usize) + i;
                                valid_sl[dst_i >> 6] |= 1u64 << (dst_i & 63);
                            }
                        }
                    }
                }
            }
        }
        let tail = n.saturating_sub(filled) * es + VEC_PAD;
        out_cells.bytes_mut()[filled * es..filled * es + tail].fill(0);
        self.child_ints(g, c);
        Ok(())
    }

    fn decode_child_kinds(&mut self, g: usize, c: usize) -> Result<(), SiftError> {
        let n = self.groups[g].n_elems as usize;
        let leaf = self.groups[g].spec.child[c].leaf;
        let mut value: *const u64 = ptr::null();
        for v in 0..c {
            if self.groups[g].spec.child[v].leaf == leaf && !self.groups[g].spec.child[v].kind {
                value = self.groups[g].child_valid[v];
            }
        }
        if value.is_null() {
            return Err(SiftError::invariant("pull child kind has no decoded value column"));
        }
        let kind_bytes = (n * size_of::<i64>()).max(1) + VEC_PAD;
        let kind = self.gran_cx.alloc_aligned(kind_bytes, VEC_ALIGN, true)?.cast::<i64>();
        let tag = self.gran_cx.alloc_aligned(n.max(1), 1, false)?;
        // SAFETY: `granule.view` is open; `tag`, `value`, and `kind` cover `n` elements.
        unsafe {
            call_eb(|eb| {
                sift_f2as_pg_gran_read(
                    ptr::from_mut(&mut self.granule.view).cast(),
                    leaf,
                    2,
                    tag.cast(),
                    ptr::null_mut(),
                    0,
                    eb,
                )
            })?;
            let (val_sl, tag_sl, kind_sl) =
                (opt_slice(value, n.div_ceil(64)), opt_slice(tag, n), opt_slice_mut(kind, n));
            for e in 0..n {
                let is_val = ((val_sl[e >> 6] >> (e & 63)) & 1) != 0;
                kind_sl[e] = elem_kind_val(!is_val, tag_sl[e], SIFT_COLTAG_JNULL);
            }
            let words = n.div_ceil(64);
            let valid = self.gran_cx.alloc_aligned((words + 1) * size_of::<u64>(), VEC_ALIGN, true)?.cast::<u64>();
            if words > 0 {
                opt_slice_mut(valid, words).fill(u64::MAX);
            }
            let gr = &mut self.groups[g];
            gr.child_data[c] = kind.cast();
            gr.child_valid[c] = valid;
            gr.child_type[c] = SVEC_I64;
            Ok(())
        }
    }

    fn decode_children(&mut self, g: usize) -> Result<(), SiftError> {
        let nchild = self.groups[g].spec.nchild.max(0) as usize;
        for c in 0..nchild {
            let pc = self.groups[g].spec.child[c];
            let dict = pc.vec_type == SVEC_DICT32;
            self.groups[g].child_dict[c] = ptr::null_mut();
            if self.groups[g].n_elems == 0 {
                self.empty_children(g)?;
                return Ok(());
            } else if pc.kind {
                self.decode_child_kinds(g, c)?;
            } else if dict && self.decode_child_codes(g, c)? {
                self.stats.child_dict_granules += 1;
            } else {
                let vt = if dict { SVEC_STRVIEW } else { pc.vec_type };
                self.decode_child_vec(g, c, vt)?;
                if dict {
                    self.stats.child_str_granules += 1;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn decode_groups(&mut self) -> Result<(), SiftError> {
        let mut nc = 0usize;
        for gr in self.groups.iter() {
            if gr.has_layout && gr.spec.image == 0 && gr.n_elems > 0 && gr.nruns > 0 {
                for c in 0..gr.spec.nchild.max(0) as usize {
                    self.chunks[nc] = gr.spec.child[c].leaf + 1;
                    nc += 1;
                }
            }
        }
        if nc > 0 {
            // SAFETY: `self.rel`, `self.granule.lazy`, and `self.chunks[..nc]` are valid.
            unsafe {
                call_eb(|eb| {
                    sift_f2as_pg_lazy_gran_load(
                        self.rel,
                        ptr::from_mut(&mut self.granule.lazy),
                        self.chunks.as_mut_ptr(),
                        nc as c_int,
                        eb,
                    )
                })?;
            }
        }
        let p_n = self.granule.n;
        for gu in 0..self.groups.len() {
            let (has_layout, image, n_elems, nruns, nchild) = {
                let gr = &self.groups[gu];
                (gr.has_layout, gr.spec.image, gr.n_elems, gr.nruns, gr.spec.nchild)
            };
            if has_layout && image == 0 && n_elems > 0 && nruns == 0 && nchild > 0 {
                self.stats.child_streams_skipped += 1;
                let offs = self.gran_cx.alloc_zeroed::<u32>((p_n as usize) + 1)?;
                let gr = &mut self.groups[gu];
                gr.lay = CSiftArrayLayout {
                    n_parents: p_n,
                    n_elems: 0,
                    block_elem_off: ptr::null(),
                    lengths: ptr::null(),
                    offsets: offs,
                };
                gr.n_elems = 0;
                self.empty_children(gu)?;
            } else {
                if n_elems > 0 {
                    self.stats.child_chunks += i64::from(nchild);
                }
                if has_layout && image == 0 {
                    self.decode_children(gu)?;
                }
            }
        }
        Ok(())
    }
}
