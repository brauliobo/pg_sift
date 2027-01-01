use crate::common::call_eb;
use crate::leaf::pg::{
    CF2Batch, CSiftStoreScanOpts, sift_f2as_pg_err_raise, sift_f2as_pg_store_open, sift_f2as_pg_store_scan_close,
    sift_f2as_pg_store_scan_next, sift_f2as_pg_store_scan_open,
};
use crate::sink::cells::{ColViewReader, vec_cell_size};
use crate::sink::image::CSiftStrCell;
use crate::sink::pull::{Pull, TableScan};
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_f2_agg::scan::{
    SIFT_COLTAG_JNULL, SIFT_COLTAG_NONE, SIFT_COLTAG_ROOTKEY, SIFT_COLTAG_UNKNOWN, elem_kind_val, elem_unheld,
    pull_array_unheld, push_unique_leaf,
};
use sift_host::SiftError;
use sift_pg_agg_exec::{SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_f2_storage::consts::SIFT_F2_PULL_MAX_CHILD;
use sift_vec::{VEC_ALIGN, VEC_PAD};

#[inline]
unsafe fn sift_array_layout_from_lengths(lens: *const i64, isnull: *const bool, n: u32, out: *mut CSiftArrayLayout) {
    // SAFETY: forwards to `sift_pg_col` helper with valid pointers for `n` parents.
    unsafe { sift_pg_col::gran::tramps_b::sift_array_layout_from_lengths(lens, isnull, n, out.cast()) };
}

impl Pull {
    pub(crate) fn table_fill_slice(&mut self, off: u16, cnt: u16) -> Result<(), SiftError> {
        let Some(tbl) = self.table.as_ref() else {
            return Ok(());
        };
        let views = tbl.batch.views;
        for idx in 0..self.columns.len() {
            let leaf = self.columns[idx].spec.leaf as usize;
            // SAFETY: `views` holds one `CColView` per leaf of the table.
            let cv = unsafe { opt_slice(views, leaf + 1)[leaf] };
            self.fill_col_from_view(idx, &cv, off, cnt)?;
        }
        Ok(())
    }

    pub(crate) fn table_payload(&self, idx: usize, at: u32, len: &mut u32) -> *const c_char {
        let Some(tbl) = self.table.as_ref() else {
            return ptr::null();
        };
        let leaf = self.columns[idx].spec.leaf as usize;
        let au = at as usize;
        // SAFETY: `tbl.batch.views` covers `leaf`; `xpay`/`xplen` cover `au` when non-null.
        unsafe {
            let cv = &opt_slice(tbl.batch.views, leaf + 1)[leaf];
            let xp = opt_slice(cv.xpay, au + 1).get(au).copied().unwrap_or(ptr::null());
            if xp.is_null() {
                return ptr::null();
            }
            *len = opt_slice(cv.xplen, au + 1)[au];
            xp
        }
    }

    pub(crate) fn table_tag(&self, idx: usize, at: u32) -> u8 {
        let Some(tbl) = self.table.as_ref() else {
            return SIFT_COLTAG_UNKNOWN;
        };
        let leaf = self.columns[idx].spec.leaf as usize;
        let au = at as usize;
        // SAFETY: `tbl.batch.views` covers `leaf`; `cv.tag` covers `au` when non-null.
        unsafe {
            let cv = &opt_slice(tbl.batch.views, leaf + 1)[leaf];
            opt_slice(cv.tag, au + 1).get(au).copied().unwrap_or(SIFT_COLTAG_UNKNOWN)
        }
    }

    unsafe fn table_granule(
        &mut self,
        views: *const CColView,
        tid: *const u64,
        live: *const u64,
        bn: u32,
    ) -> Result<(), SiftError> {
        self.reset_granule()?;
        // SAFETY: switches to `gran_cx` for granule-scoped allocations.
        unsafe {
            let _mcxt = self.gran_cx.switch();
            let bnu = bn as usize;
            let words = bnu.div_ceil(64) + 1;
            let p_live = self.gran_cx.alloc_zeroed::<u64>(words)?;
            let p_poison = self.gran_cx.alloc_zeroed::<u64>(words)?;
            if !live.is_null() && bn > 0 {
                copy_opt(live, p_live, bnu.div_ceil(64));
            }
            self.granule.n = bn;
            self.granule.next = 0;
            self.granule.tids = tid;
            self.granule.live = p_live;
            self.granule.poison = p_poison;

            for gu in 0..self.groups.len() {
                let sg = self.groups[gu].spec;
                if sg.image != 0 {
                    let leaf = sg.leaf as usize;
                    let cv = &opt_slice(views, leaf + 1)[leaf];
                    let img = self.gran_cx.alloc_uninit::<CSiftStrCell>(bnu.max(1))?;
                    let tag = self.gran_cx.alloc_uninit::<u8>(bnu.max(1))?;
                    let (img_sl, tag_sl) = (opt_slice_mut(img, bnu), opt_slice_mut(tag, bnu));
                    let (s_sl, slen_sl, cv_tag) =
                        (opt_slice(cv.s, bnu), opt_slice(cv.slen, bnu), opt_slice(cv.tag, bnu));
                    for (r, &isnull) in opt_slice(cv.isnull, bnu).iter().enumerate() {
                        img_sl[r].write(CSiftStrCell {
                            p: if isnull { ptr::null() } else { s_sl[r] },
                            len: if isnull { 0 } else { slen_sl[r] },
                            isnull,
                        });
                        tag_sl[r].write(cv_tag.get(r).copied().unwrap_or(0));
                    }
                    let img_ptr: *const CSiftStrCell = img.cast();
                    let tag_ptr: *const u8 = tag.cast();
                    let imgs = opt_slice(img_ptr, bnu);
                    let tags = opt_slice(tag_ptr, bnu);
                    self.image_elems(gu, imgs, tags)?;
                    continue;
                }
                if sg.leaf < 0 {
                    self.no_layout(gu)?;
                    continue;
                }
                let leaf = sg.leaf as usize;
                let lcv = &opt_slice(views, leaf + 1)[leaf];
                let doc_valid = self.gran_cx.alloc_zeroed::<u64>(words)?;
                let (ne, lay_offsets) = {
                    let gr = &mut self.groups[gu];
                    gr.doc_valid = doc_valid;
                    gr.has_layout = true;
                    let poison_sl = opt_slice_mut(p_poison, words);
                    let dv_sl = opt_slice_mut(doc_valid, words);
                    let lcv_isnull = opt_slice(lcv.isnull, bnu);
                    let lcv_tag = opt_slice(lcv.tag, bnu);
                    for r in 0..bnu {
                        if let Some(&tg) = lcv_tag.get(r) {
                            if pull_array_unheld(
                                tg,
                                sg.absent_empty,
                                SIFT_COLTAG_UNKNOWN,
                                SIFT_COLTAG_NONE,
                                SIFT_COLTAG_ROOTKEY,
                            ) {
                                poison_sl[r >> 6] |= 1u64 << (r & 63);
                            }
                        }
                        if !lcv_isnull[r] {
                            dv_sl[r >> 6] |= 1u64 << (r & 63);
                        }
                    }
                    sift_array_layout_from_lengths(lcv.i, lcv.isnull, bn, &mut gr.lay);
                    gr.n_elems = gr.lay.n_elems;
                    (gr.n_elems as usize, gr.lay.offsets)
                };
                let offs = opt_slice(lay_offsets, bnu + 1);
                for cu in 0..sg.nchild.max(0) as usize {
                    let pc = sg.child[cu];
                    let cleaf = pc.leaf as usize;
                    let ccv = &opt_slice(views, cleaf + 1)[cleaf];
                    let vt = if pc.kind {
                        SVEC_I64
                    } else if pc.vec_type == SVEC_DICT32 {
                        SVEC_STRVIEW
                    } else {
                        pc.vec_type
                    };
                    let ewords = ne.div_ceil(64) + 1;
                    let cvalid = self.gran_cx.alloc_zeroed::<u64>(ewords)?;
                    let es = vec_cell_size(vt);
                    let cdata = self.gran_cx.alloc_aligned((ne * es).max(1) + VEC_PAD, VEC_ALIGN, true)?;
                    {
                        let gr = &mut self.groups[gu];
                        gr.child_type[cu] = vt;
                        gr.child_dict[cu] = ptr::null_mut();
                        gr.child_valid[cu] = cvalid;
                        gr.child_data[cu] = cdata.cast();
                    }
                    let reader = ColViewReader::new(ccv, ne);
                    let cvalid_sl = opt_slice_mut(cvalid, ewords);
                    for r in 0..bnu {
                        let lo = offs[r] as usize;
                        let hi = offs[r + 1] as usize;
                        for e in lo..hi {
                            let isnull = reader.is_null(e);
                            let tg = reader.tag(e);
                            if pc.kind {
                                ptr::write_unaligned(
                                    cdata.cast::<i64>().add(e),
                                    elem_kind_val(isnull, tg, SIFT_COLTAG_JNULL),
                                );
                            } else if !isnull {
                                let cell = reader.cell(e);
                                self.put_cell(vt, cdata, e as u32, &cell, false)?;
                            }
                            if !pc.kind && elem_unheld(isnull, tg, SIFT_COLTAG_JNULL) {
                                opt_slice_mut(p_poison, words)[r >> 6] |= 1u64 << (r & 63);
                            }
                            if pc.kind || !isnull {
                                cvalid_sl[e >> 6] |= 1u64 << (e & 63);
                            }
                        }
                    }
                    self.child_ints(gu, cu);
                }
            }
            if !self.groups.is_empty() {
                let poison_sl = opt_slice_mut(p_poison, words);
                for col in self.columns.iter() {
                    let leaf = col.spec.leaf as usize;
                    if !opt_slice(self.key_leaf, leaf + 1)[leaf] {
                        continue;
                    }
                    let cv = &opt_slice(views, leaf + 1)[leaf];
                    for (r, &tg) in opt_slice(cv.tag, bnu).iter().enumerate() {
                        if tg != 0 && tg != SIFT_COLTAG_JNULL {
                            poison_sl[r >> 6] |= 1u64 << (r & 63);
                        }
                    }
                }
            }
            self.stats.granules_read += 1;
            Ok(())
        }
    }

    pub(crate) fn table_advance(&mut self) -> Result<bool, SiftError> {
        let Some(tbl) = self.table.as_mut() else {
            return Ok(false);
        };
        // SAFETY: `tbl.scan` is an open store scan.
        let got = unsafe {
            call_eb(|eb| {
                sift_f2as_pg_store_scan_next(
                    tbl.scan,
                    &mut tbl.part,
                    &mut tbl.run,
                    &mut tbl.at,
                    ptr::from_mut(&mut tbl.batch),
                    eb,
                )
            })?
        };
        if !got {
            return Ok(false);
        }
        let (views, tid, live, bn) = (tbl.batch.views, tbl.batch.tid, tbl.batch.live, tbl.batch.n.max(0) as u32);
        // SAFETY: `tbl.batch` pointers are valid for `bn` rows until the next `store_scan_next`.
        unsafe { self.table_granule(views, tid, live, bn) }?;
        Ok(true)
    }

    pub(crate) fn table_end(&mut self) -> Result<(), SiftError> {
        if let Some(tbl) = self.table.as_mut() {
            if !tbl.scan.is_null() {
                let scan = tbl.scan;
                tbl.scan = ptr::null_mut();
                // SAFETY: `scan` was opened by `sift_f2as_pg_store_scan_open`.
                unsafe { call_eb(|eb| sift_f2as_pg_store_scan_close(scan, eb))? };
            }
        }
        Ok(())
    }

    pub(crate) fn begin_table(&mut self) -> Result<(), SiftError> {
        if !self.masks.is_empty() {
            // SAFETY: raises formatted error through `eb`.
            return unsafe {
                call_eb(|eb| {
                    sift_f2as_pg_err_raise(
                        2,
                        ptr::null_mut(),
                        0,
                        c"the pull of a sift_table reads no mask".as_ptr(),
                        c"".as_ptr(),
                        eb,
                    );
                })
            };
        }
        let max_leaves = (self.columns.len() + self.groups.len() * (1 + SIFT_F2_PULL_MAX_CHILD)).max(1);
        let mut leaves = vec![0i32; max_leaves];
        let mut nleaves = 0usize;
        for col in self.columns.iter() {
            push_unique_leaf(&mut leaves, &mut nleaves, col.spec.leaf);
        }
        for gr in self.groups.iter() {
            let sg = &gr.spec;
            if sg.leaf >= 0 {
                push_unique_leaf(&mut leaves, &mut nleaves, sg.leaf);
                for c in 0..sg.nchild.max(0) as usize {
                    push_unique_leaf(&mut leaves, &mut nleaves, sg.child[c].leaf);
                }
            }
        }
        // SAFETY: `self.rel` is a live `sift_table` relation; `opts` is allocated in `cx` because `store_scan_open` keeps its pointer.
        unsafe {
            let store = call_eb(|eb| sift_f2as_pg_store_open(self.rel, eb))?;
            if store.is_null() {
                return Ok(());
            }
            let opts = self.cx.alloc_zeroed::<CSiftStoreScanOpts>(1)?;
            let lbuf = self.cx.alloc_uninit::<c_int>(nleaves.max(1))?.cast::<c_int>();
            if nleaves > 0 {
                copy_opt(leaves.as_ptr(), lbuf, nleaves);
            }
            let store_ref = &*store;
            let ncols = store_ref.ncols.max(1) as usize;
            let nan = self.cx.alloc_zeroed::<bool>(ncols)?;
            let nan_sl = opt_slice_mut(nan, ncols);
            for col in self.columns.iter() {
                if col.spec.nan && col.spec.leaf >= 0 && (col.spec.leaf as usize) < ncols {
                    nan_sl[col.spec.leaf as usize] = true;
                }
            }
            let o = &mut *opts;
            o.rel = self.rel;
            o.store = store;
            o.snap = self.snap;
            o.leaves = lbuf;
            o.nleaves = nleaves as c_int;
            o.gran_sink = self.spec.gran_sink.map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
            o.gran_arg = self.spec.gran_arg;
            o.gran_flush = self.spec.gran_flush.map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
            o.zones = self.spec.zones.cast();
            o.nzones = self.spec.nzones;
            o.nan_leaves = nan;
            o.skip_gens = self.spec.skip_gens;
            o.nskip_gens = self.spec.nskip_gens;
            o.plan = self.spec.plan.cast();
            let scan = call_eb(|eb| sift_f2as_pg_store_scan_open(o, eb))?;
            self.table = Some(TableScan {
                scan,
                run: ptr::null_mut(),
                at: 0,
                part: ptr::null_mut(),
                batch: CF2Batch {
                    views: ptr::null(),
                    tid: ptr::null(),
                    live: ptr::null(),
                    scores: ptr::null(),
                    maybe: ptr::null(),
                    part: ptr::null(),
                    n: 0,
                    batch_flags: 0,
                    load_leaves: ptr::null(),
                    load_elems: ptr::null(),
                    leaf_zone: ptr::null(),
                    load_ctx: ptr::null_mut(),
                },
            });
            self.kinds = store_ref.kinds.cast();
            self.key_leaf = sift_pg_f2_storage::storage::store::sift_f2_path_key_leaves(store);
            Ok(())
        }
    }
}
