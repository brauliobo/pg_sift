//! Split submodule of `stage_cursor`.

use super::*;

pub(super) unsafe fn load_chunk(cur: &mut CStageSliceCursor) -> Result<bool, SiftError> {
    // SAFETY: `cur` is a valid opened `StageSliceCursor`.
    unsafe {
        if !cur.streaming && cur.chunk_idx >= cur.nchunks {
            cur.done = true;
            return Ok(false);
        }
        let mut hdr = CStageChunkHdr::default();
        let mut comp_src: *const u8 = ptr::null();
        if cur.streaming {
            cursor_read_spill(
                cur,
                (&mut hdr as *mut CStageChunkHdr).cast(),
                core::mem::size_of::<CStageChunkHdr>(),
            )?;
            if hdr.nrows == 0 {
                cur.done = true;
                return Ok(false);
            }
            if hdr.alg == SIFT_CC_ALG_NONE {
                cursor_ensure_raw(cur, hdr.raw_len)?;
                cursor_read_spill(cur, cur.raw_buf.cast(), hdr.raw_len as usize)?;
            } else {
                let cbuf = cursor_ensure_comp(cur, hdr.comp_len)?;
                cursor_read_spill(cur, cbuf.cast(), hdr.comp_len as usize)?;
                comp_src = cbuf.cast();
            }
        } else {
            let hdrs = cur.chunk_hdrs.cast::<CStageChunkHdr>();
            hdr = *hdrs.add(cur.chunk_idx as usize);
            cur.chunk_idx += 1;
            if !cur.mem_base.is_null() {
                comp_src = cur.mem_base.cast::<u8>().add(cur.mem_off);
                cur.mem_off += hdr.comp_len as usize;
            } else if hdr.alg == SIFT_CC_ALG_NONE {
                cursor_ensure_raw(cur, hdr.raw_len)?;
                cursor_read_spill(cur, cur.raw_buf.cast(), hdr.raw_len as usize)?;
            } else {
                let cbuf = cursor_ensure_comp(cur, hdr.comp_len)?;
                cursor_read_spill(cur, cbuf.cast(), hdr.comp_len as usize)?;
                comp_src = cbuf.cast();
            }
        }

        let mut p: *const u8 = if hdr.alg == SIFT_CC_ALG_NONE {
            if !cur.mem_base.is_null() {
                comp_src
            } else {
                cur.raw_buf.cast()
            }
        } else {
            cursor_ensure_raw(cur, hdr.raw_len)?;
            let ok = sift_colz_decompress(
                hdr.alg as c_int,
                comp_src.cast(),
                hdr.comp_len as usize,
                cur.raw_buf.cast(),
                hdr.raw_len as usize,
            );
            if !ok {
                return Err(corrupt_err("sift: staged build chunk decompression failed"));
            }
            if !cur.streaming && cur.chunk_idx >= cur.nchunks && !cur.comp_buf.is_null() {
                scope_free(cur.comp_buf.cast());
                cur.comp_buf = ptr::null_mut();
                cur.comp_cap = 0;
            }
            cur.raw_buf.cast()
        };
        let end = p.add(hdr.raw_len as usize);
        let nrows = hdr.nrows;

        let prev_demand = cur.scratch_used + cur.scratch_ovf_bytes;
        cursor_free_ovf(cur);
        let need_scratch =
            stage_chunk_scratch_impl(&*cur.spec.cast(), nrows, hdr.ndels, hdr.raw_len)
                .max(prev_demand);
        if need_scratch > cur.scratch_cap {
            let new_cap = need_scratch.max(cur.scratch_cap.saturating_mul(2));
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(sift_r3_st_chunk_cx(
                (cur as *const CStageSliceCursor).cast(),
            ));
            let res = if !cur.scratch_buf.is_null() {
                let mut eb = SiftErrBuf::zeroed();
                let q = sift_r3_rb_repalloc_huge(cur.scratch_buf.cast(), new_cap, &mut eb);
                if q.is_null() {
                    Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb))
                } else {
                    Ok(q.cast::<c_char>())
                }
            } else {
                scope_alloc_huge(new_cap).map(|q| q.cast::<c_char>())
            };
            sift_r3_mcxt_switch(old);
            cur.scratch_buf = res?;
            cur.scratch_cap = new_cap;
        }
        cur.scratch_used = 0;

        cur.chunk_nrows = nrows;
        cur.row = 0;
        let mut cflags = 0u8;
        read_bytes(&mut p, end, &mut cflags, 1)?;
        cur.all_frozen = (cflags & STAGE_CHUNK_ALL_FROZEN) != 0;
        cur.tid = decode_compact_ints(cur, nrows, &mut p, end)?.cast::<u64>();
        if !cur.all_frozen {
            let xm = cursor_arena_alloc(cur, (nrows as usize) * 4)?.cast::<u32>();
            let cm = cursor_arena_alloc(cur, (nrows as usize) * 4)?.cast::<u32>();
            let xm_src = take_bytes(&mut p, end, (nrows as usize) * 4)?;
            let cm_src = take_bytes(&mut p, end, (nrows as usize) * 4)?;
            ptr::copy_nonoverlapping(xm_src, xm.cast(), (nrows as usize) * 4);
            ptr::copy_nonoverlapping(cm_src, cm.cast(), (nrows as usize) * 4);
            cur.xmin = xm;
            cur.cmin = cm;
        } else {
            cur.xmin = ptr::null();
            cur.cmin = ptr::null();
        }

        let spec = &*cur.spec;
        let nc = spec.ncols as usize;
        cur.cols = cursor_arena_alloc(cur, nc * core::mem::size_of::<CStageColView>())?.cast();
        ptr::write_bytes(cur.cols, 0, nc);
        for c in 0..nc {
            let mut empty_grp = false;
            let par = if !spec.parent.is_null() {
                *spec.parent.add(c)
            } else {
                -1
            };
            if par < 0 {
                let is_grp = *cur.is_group_parent.add(c);
                decode_col_view(cur, c, nrows, &mut p, end, &mut empty_grp)?;
                if is_grp {
                    let es = cursor_arena_alloc(cur, ((nrows as usize) + 1) * 4)?.cast::<u32>();
                    *es = 0;
                    if empty_grp {
                        ptr::write_bytes(es.add(1), 0, nrows as usize);
                    } else {
                        decode_compact_u32s(es.add(1), nrows, &mut p, end)?;
                        for r in 0..nrows as usize {
                            *es.add(r + 1) += *es.add(r);
                        }
                    }
                    (*cur.cols.add(c)).estart = es;
                }
            } else {
                let nelem = *(*cur.cols.add(par as usize)).estart.add(nrows as usize);
                decode_col_view(cur, c, nelem, &mut p, end, &mut empty_grp)?;
            }
        }

        let keys = cursor_arena_alloc(cur, (nrows as usize) * SIFT_BOUND_BYTES)?
            .cast::<[u8; SIFT_BOUND_BYTES]>();
        if spec.nsort == 0 {
            ptr::write_bytes(keys, 0, nrows as usize);
        } else {
            let ncomp = spec_int_keys(&*ptr::from_ref(spec).cast()).min(SIFT_BOUND_COMPS as c_int);
            for r in 0..nrows as usize {
                let mut b: SiftBound = core::mem::zeroed();
                sift_bound_clear(&mut b);
                for k in 0..ncomp as usize {
                    let col = *spec.sort_cols.add(k) as usize;
                    let sf = *spec.sort_flags.as_ptr().add(k);
                    let cv = &*cur.cols.add(col);
                    if cv.all_null || (!cv.isnull.is_null() && *cv.isnull.add(r)) {
                        sift_bound_push_key_null(&mut b, sf.into());
                    } else {
                        sift_bound_push_key_i64(&mut b, *cv.i.add(r), sf.into());
                    }
                }
                if ncomp == spec.nsort && !spec.sort_without_tid {
                    sift_bound_push_tid(&mut b, *cur.tid.add(r));
                }
                sift_bound_pack(&b, (*keys.add(r)).as_mut_ptr());
            }
        }
        cur.keys = keys;

        read_bytes(&mut p, end, (&mut cur.ndels as *mut u32).cast(), 4)?;
        cur.del_at = 0;
        if cur.ndels > 0 {
            let dbytes = (cur.ndels as usize) * core::mem::size_of::<CSliceStageDel>();
            let ds = cursor_arena_alloc(cur, dbytes)?.cast::<CSliceStageDel>();
            let dsrc = take_bytes(&mut p, end, dbytes)?;
            ptr::copy_nonoverlapping(dsrc, ds.cast(), dbytes);
            cur.dels = ds;
        } else {
            cur.dels = ptr::null();
        }
        cursor_set_key_prefix(cur);
        if sift_r3_st_in_validation() && !(*cur.slice.cast::<CStageSlice>()).keys_only {
            sift_r3_st_stats_add(STAT_VAL_PAYLOAD_DECODED, hdr.raw_len as u64);
        }
        sift_r3_st_stats_add(STAT_CHUNKS_DECODED, 1);
        Ok(true)
    }
}

pub(crate) unsafe fn stage_cursor_open_impl(
    merge_cx: *mut c_void,
    slice_ptr: *const CStageSlice,
    spec: *const CPartSpec,
    is_group_parent: *const bool,
    io_cap: u32,
    mem_base: *const c_void,
    spill_file: *mut c_void,
    owns_file: bool,
    comp_scratch: *mut CStringInfoData,
) -> Result<*mut CStageSliceCursor, SiftError> {
    // SAFETY: `merge_cx`, `slice_ptr`, `spec`, `is_group_parent` are valid.
    unsafe {
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(merge_cx);
        let res = (|| -> Result<*mut CStageSliceCursor, SiftError> {
            let ext = scope_alloc(core::mem::size_of::<CStageSliceCursorExt>(), true)?
                .cast::<CStageSliceCursorExt>();
            let cur = &mut (*ext).pub_;
            let sl = &*slice_ptr;
            cur.slice = slice_ptr.cast();
            cur.spec = spec.cast();
            cur.is_group_parent = is_group_parent;
            cur.mem_base = if !mem_base.is_null() {
                mem_base.cast::<c_char>().add(sl.offset as usize)
            } else {
                ptr::null()
            };
            cur.spill_file = spill_file;
            cur.owns_file = owns_file;
            cur.comp_scratch = comp_scratch;

            let mut shdr = CStageSliceHdr::default();
            if !mem_base.is_null() {
                ptr::copy_nonoverlapping(
                    cur.mem_base.cast::<u8>(),
                    (&mut shdr as *mut CStageSliceHdr).cast(),
                    core::mem::size_of::<CStageSliceHdr>(),
                );
                cur.mem_off = core::mem::size_of::<CStageSliceHdr>();
                if shdr.magic != STAGE_SLICE_MAGIC {
                    return Err(corrupt_err("sift: staged build slice header corrupt"));
                }
                cur.nchunks = shdr.nchunks;
                cur.streaming = shdr.nchunks == 0;
                if !cur.streaming {
                    let hbytes = (shdr.nchunks as usize) * core::mem::size_of::<CStageChunkHdr>();
                    cur.chunk_hdrs = scope_alloc(hbytes, false)?;
                    ptr::copy_nonoverlapping(
                        cur.mem_base.cast::<u8>().add(cur.mem_off),
                        cur.chunk_hdrs.cast(),
                        hbytes,
                    );
                    cur.mem_off += hbytes;
                }
            } else {
                sift_r3_st_stats_add(STAT_BUF_FILE_SEEKS, 1);
                let mut eb = SiftErrBuf::zeroed();
                check_host(
                    sift_host_buffile_seek(spill_file.cast(), sl.fileno, sl.offset, 0, &mut eb),
                    &eb,
                )?;
                if !owns_file {
                    check_host(
                        sift_r3_stage_buffile_tell(
                            spill_file,
                            &mut cur.next_fileno,
                            &mut cur.next_offset,
                            &mut eb,
                        ),
                        &eb,
                    )?;
                }
                cursor_read_spill(
                    cur,
                    (&mut shdr as *mut CStageSliceHdr).cast(),
                    core::mem::size_of::<CStageSliceHdr>(),
                )?;
                if shdr.magic != STAGE_SLICE_MAGIC {
                    return Err(corrupt_err("sift: staged build slice header corrupt"));
                }
                cur.nchunks = shdr.nchunks;
                cur.streaming = shdr.nchunks == 0;
                if !cur.streaming {
                    let hbytes = (shdr.nchunks as usize) * core::mem::size_of::<CStageChunkHdr>();
                    cur.chunk_hdrs = scope_alloc(hbytes, false)?;
                    cursor_read_spill(cur, cur.chunk_hdrs.cast(), hbytes)?;
                }
                if cur.streaming || cur.nchunks > 1 {
                    let mut cap = io_cap.max(4096);
                    if sl.comp_len > 0 && sl.comp_len < cap {
                        cap = sl
                            .comp_len
                            .max(core::mem::size_of::<CStageSliceHdr>() as u32);
                    }
                    cur.io_cap = cap;
                    cur.io_buf = scope_alloc(cap as usize, false)?.cast();
                }
            }
            let _ = load_chunk(cur)?;
            Ok(cur as *mut CStageSliceCursor)
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}

pub(crate) unsafe fn stage_cursor_close_impl(
    cur_ptr: *mut CStageSliceCursor,
) -> Result<(), SiftError> {
    // SAFETY: `cur_ptr` was allocated by `stage_cursor_open_impl`.
    unsafe {
        let ext = &mut *cur_ptr.cast::<CStageSliceCursorExt>();
        let cur = &mut ext.pub_;
        if cur.owns_file && !cur.spill_file.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            check_host(sift_r3_st_buffile_close_try(cur.spill_file, &mut eb), &eb)?;
        }
        scope_free(cur.io_buf.cast());
        scope_free(cur.comp_buf.cast());
        scope_free(cur.raw_buf.cast());
        cursor_free_ovf(cur);
        scope_free(cur.scratch_buf.cast());
        scope_free(cur.chunk_hdrs);
        if !ext.emit_elem_buf.is_null() {
            for c in 0..ext.emit_ncols as usize {
                scope_free((*ext.emit_elem_buf.add(c)).cast());
            }
            scope_free(ext.emit_elem_buf.cast());
        }
        scope_free(ext.emit_elem_cap.cast());
        scope_free(ext.emit_elem.cast());
        scope_free(ext.emit_cells.cast());
        scope_free(cur_ptr.cast());
        Ok(())
    }
}

pub(super) unsafe fn cursor_cmp_col(
    a: &CStageSliceCursor,
    ra: usize,
    b: &CStageSliceCursor,
    rb: usize,
    c: usize,
) -> c_int {
    // SAFETY: `ra` and `rb` are in bounds for `a.cols[c]` and `b.cols[c]`.
    unsafe {
        let ca = &*a.cols.add(c);
        let cb = &*b.cols.add(c);
        let kind = *(*a.spec).kinds.add(c);
        if kind == SIFT_CELL_INT as c_int {
            let va = *ca.i.add(ra);
            let vb = *cb.i.add(rb);
            if va < vb {
                -1
            } else if va > vb {
                1
            } else {
                0
            }
        } else if kind == SIFT_CELL_F8 as c_int {
            let va = *ca.f.add(ra);
            let vb = *cb.f.add(rb);
            if va.is_nan() {
                if vb.is_nan() { 0 } else { 1 }
            } else if vb.is_nan() || va < vb {
                -1
            } else if va > vb {
                1
            } else {
                0
            }
        } else {
            let la = *ca.slen.add(ra) as usize;
            let lb = *cb.slen.add(rb) as usize;
            let sa = if la == 0 {
                &[]
            } else {
                slice::from_raw_parts((*ca.s.add(ra)).cast::<u8>(), la)
            };
            let sb = if lb == 0 {
                &[]
            } else {
                slice::from_raw_parts((*cb.s.add(rb)).cast::<u8>(), lb)
            };
            match sa.cmp(sb) {
                core::cmp::Ordering::Less => -1,
                core::cmp::Ordering::Greater => 1,
                core::cmp::Ordering::Equal => 0,
            }
        }
    }
}

pub(super) unsafe fn col_view_cell(cv: &CStageColView, kind: c_int, idx: usize) -> CCell {
    // SAFETY: `idx` is in bounds for `cv`.
    unsafe {
        let mut cell = CCell {
            isnull: cv.all_null || (!cv.isnull.is_null() && *cv.isnull.add(idx)),
            tag: if !cv.tag.is_null() {
                *cv.tag.add(idx)
            } else {
                0
            },
            ..CCell::default()
        };
        if !cell.isnull {
            if kind == SIFT_CELL_INT as c_int {
                cell.i = *cv.i.add(idx);
            } else if kind == SIFT_CELL_F8 as c_int {
                cell.f = *cv.f.add(idx);
            } else {
                cell.s = *cv.s.add(idx);
                cell.slen = *cv.slen.add(idx);
            }
        }
        if !cv.xpay.is_null() {
            cell.xp = *cv.xpay.add(idx);
            cell.xplen = *cv.xplen.add(idx);
        }
        cell
    }
}

pub(crate) unsafe fn stage_cursor_emit_impl(
    cur_ptr: *mut CStageSliceCursor,
    dst_rb: *mut CRowBuf,
    del_out: *mut CSliceStageDel,
    has_del_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `cur_ptr` and `dst_rb` are valid.
    unsafe {
        let ext = &mut *cur_ptr.cast::<CStageSliceCursorExt>();
        let cur = &mut ext.pub_;
        let spec = &*cur.spec;
        let r = cur.row as usize;
        let tid = *cur.tid.add(r);
        let xmin = if cur.all_frozen {
            FROZEN_TRANSACTION_ID
        } else {
            *cur.xmin.add(r)
        };
        let cmin = if cur.all_frozen { 0 } else { *cur.cmin.add(r) };

        if ext.emit_cells.is_null() {
            let nc = spec.ncols.max(1) as usize;
            let old = sift_r3_mcxt_current();
            sift_r3_mcxt_switch(sift_r3_st_chunk_cx(cur_ptr.cast()));
            let alloc_res = (|| -> Result<(), SiftError> {
                ext.emit_ncols = nc as c_int;
                ext.emit_cells = scope_alloc(nc * core::mem::size_of::<CCell>(), false)?.cast();
                ext.emit_elem = scope_alloc(nc * 8, true)?.cast();
                ext.emit_elem_buf = scope_alloc(nc * 8, true)?.cast();
                ext.emit_elem_cap = scope_alloc(nc * 4, true)?.cast();
                Ok(())
            })();
            sift_r3_mcxt_switch(old);
            alloc_res?;
        }
        let cells = ext.emit_cells;
        let elem = ext.emit_elem;
        for c in 0..spec.ncols as usize {
            let par = if !spec.parent.is_null() {
                *spec.parent.add(c)
            } else {
                -1
            };
            let kind = *spec.kinds.add(c);
            if par < 0 {
                *cells.add(c) = col_view_cell(&*cur.cols.add(c), kind, r);
            } else {
                let g = par as usize;
                let e0 = *(*cur.cols.add(g)).estart.add(r) as usize;
                let cnt = (*(*cur.cols.add(g)).estart.add(r + 1) as usize) - e0;
                if cnt == 0 {
                    *elem.add(c) = ptr::null_mut();
                } else {
                    if cnt as u32 > *ext.emit_elem_cap.add(c) {
                        let old = sift_r3_mcxt_current();
                        sift_r3_mcxt_switch(sift_r3_st_chunk_cx(cur_ptr.cast()));
                        let ncap = (cnt as u32)
                            .max(16)
                            .max((*ext.emit_elem_cap.add(c)).saturating_mul(2));
                        let bytes = (ncap as usize) * core::mem::size_of::<CCell>();
                        let prev = *ext.emit_elem_buf.add(c);
                        let res = if !prev.is_null() {
                            let mut eb = SiftErrBuf::zeroed();
                            let q = sift_host_realloc(prev.cast(), ptr::null_mut(), bytes, &mut eb);
                            if q.is_null() {
                                Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb))
                            } else {
                                Ok(q.cast::<CCell>())
                            }
                        } else {
                            scope_alloc(bytes, false).map(|q| q.cast::<CCell>())
                        };
                        sift_r3_mcxt_switch(old);
                        *ext.emit_elem_buf.add(c) = res?;
                        *ext.emit_elem_cap.add(c) = ncap;
                    }
                    let buf = *ext.emit_elem_buf.add(c);
                    *elem.add(c) = buf;
                    let cv = &*cur.cols.add(c);
                    for j in 0..cnt {
                        *buf.add(j) = col_view_cell(cv, kind, e0 + j);
                    }
                }
            }
        }
        if cur.del_at < cur.ndels && (*cur.dels.add(cur.del_at as usize)).row_idx == cur.row {
            let d = *cur.dels.add(cur.del_at as usize);
            if !del_out.is_null() && !has_del_out.is_null() {
                *del_out = CSliceStageDel {
                    row_idx: (*dst_rb).n as u32,
                    xmax: d.xmax,
                    cmax: d.cmax,
                };
                *has_del_out = true;
            }
            cur.del_at += 1;
        } else if !has_del_out.is_null() {
            *has_del_out = false;
        }
        let mut eb = SiftErrBuf::zeroed();
        check_host(
            sift_r3_st_rowbuf_add_try(
                dst_rb,
                tid,
                xmin,
                cmin,
                0,
                (*cur.keys.add(r)).as_ptr(),
                cells,
                elem.cast(),
                &mut eb,
            ),
            &eb,
        )
    }
}
