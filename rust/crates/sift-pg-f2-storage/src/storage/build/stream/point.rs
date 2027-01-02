use crate::f2::storage::common::raw_slice;
use crate::storage::build::stream::*;
use sift_f2_part::point_dir::{point_hash_bytes, point_hash_i64};
use sift_f2_part::skip_streams::{SectionCaps, SkipStreamRef, encode_section_refs};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
pub(crate) fn sift_r3_stream_skip_finish(
    w: &mut StreamWriter<'_>,
    aux: Option<&crate::f2::storage::meta::aux_budget::SiftAuxBudget>,
    out: &mut CPartBuf,
) -> Result<bool, SiftError> {
    unsafe {
        let budget = sift_r3_saux_skip_budget(aux);
        let nstreams = w.nskip_streams;
        if !w.want_skip || nstreams == 0 || (budget == 0 && !w.has_explicit_skip) {
            return Ok(false);
        }
        let off_max = limit_of(c"skip_off_max", i64::from(u32::MAX)) as u64;
        let (mut auto, mut explicit) = (0u64, 0u64);
        sift_r3_saux_skip_caps(budget, off_max, &mut auto, &mut explicit);
        let ng = w.ngranules as usize;
        let raw_streams = opt_slice(w.skip_streams, nstreams.max(0) as usize);
        let mut refs: Vec<SkipStreamRef<'_>> = Vec::with_capacity(raw_streams.len());
        for s in raw_streams {
            let cap = (s.gcap as usize).min(ng);
            let plen = opt_slice(s.plen, cap);
            let flags = opt_slice(s.flags, cap);
            let data = opt_slice(s.data.data.cast::<u8>(), s.data.len as usize);
            let sum: u64 = flags
                .iter()
                .zip(plen.iter())
                .filter(|&(&f, _)| f == SIFT_SKIP_GRAN_PRESENT)
                .map(|(_, &l)| u64::from(l))
                .sum();
            if sum != s.data.len {
                return Err(invalid_err("sift: stream skip payload offset sum mismatch"));
            }
            refs.push(SkipStreamRef {
                col: s.col,
                kind: s.kind,
                is_explicit: s.is_explicit,
                param: s.param,
                data,
                plen,
                flags,
            });
        }
        let Some(section) = encode_section_refs(&mut refs, ng, SectionCaps { auto, explicit, offset: off_max }) else {
            return Ok(false);
        };
        crate::f2::storage::build::hooks::sift_f2d_part_buf_append_try(&mut *out, &section)?;
        Ok(true)
    }
}
fn point_stream_free_col(used: &mut usize, pc: &mut CPointStreamCol) {
    if pc.cap == 0 {
        return;
    }
    unsafe {
        scope_free(pc.hashes.cast());
        scope_free(pc.refs.cast());
        *used -= (pc.cap as usize) * (8 + 4);
    }
    pc.hashes = ptr::null_mut();
    pc.refs = ptr::null_mut();
    pc.n = 0;
    pc.cap = 0;
}
fn point_stream_init(w: &mut StreamWriter<'_>, gcols: &[CColIn]) {
    unsafe {
        let max_pt_cols = limit_of(c"point_cols", SIFT_POINT_MAX_COLS as i64) as i32;
        w.point_inited = true;
        if !w.want_point {
            return;
        }
        let f = &*w.rel_info;
        let shared = w.shared;
        for c in 0..f.ncols as usize {
            if w.npt_cols >= max_pt_cols {
                break;
            }
            let col = &gcols[c];
            let ci = c as i32;
            if ci + 1 == f.spec.time_col
                || ci + 1 == f.spec.time_cols[0]
                || ci + 1 == f.spec.time_cols[1]
                || (f.spec.nsort != 0 && c == (*f.spec.sort_cols) as usize)
            {
                continue;
            }
            if col_in_key_leaf(col) || col.group1 != 0 || !col.eoff.is_null() || col_in_promo(col) || col.astext {
                continue;
            }
            if col.kind == SIFT_CELL_INT as i32 && col.hint != SIFT_CHINT_AUTO {
                continue;
            }
            if col.kind == SIFT_CELL_STR as i32
                && ((col.hint != SIFT_CHINT_AUTO && col.hint != SIFT_CHINT_UUID)
                    || col.s.is_null()
                    || col.slen.is_null())
            {
                continue;
            }
            if col.kind != SIFT_CELL_INT as i32 && col.kind != SIFT_CELL_STR as i32 {
                continue;
            }
            if c < 64 && shared.is_some_and(|sh| sh.point_dir_colmask & (1u64 << c) == 0) {
                continue;
            }
            let kk = if col.kind == SIFT_CELL_INT as i32 {
                SIFT_PK_INT64
            } else if col.hint == SIFT_CHINT_UUID {
                SIFT_PK_UUID16
            } else {
                SIFT_PK_TEXT
            };
            let idx = w.npt_cols as usize;
            w.pt_cols[idx] = CPointStreamCol {
                col: c as u16,
                key_kind: kk,
                dropped: false,
                _pad0: 0,
                hashes: ptr::null_mut(),
                refs: ptr::null_mut(),
                n: 0,
                cap: 0,
            };
            w.npt_cols = (idx + 1) as i32;
        }
    }
}
pub(crate) fn sift_r3_stream_point_add(
    w: &mut StreamWriter<'_>,
    g: u32,
    gcols: &[CColIn],
    cnt: c_int,
) -> Result<(), SiftError> {
    unsafe {
        if !w.point_inited {
            point_stream_init(w, gcols);
        }
        let npt = w.npt_cols;
        if !w.want_point || npt == 0 {
            return Ok(());
        }
        let cx = w.cx;
        let cap_mem = w.pt_mem_cap;
        let cnt_u = cnt as usize;
        for k in 0..npt as usize {
            let pc = &mut w.pt_cols[k];
            if pc.dropped {
                continue;
            }
            let c = &gcols[pc.col as usize];
            if opt_slice(c.tag, cnt_u).iter().any(|&t| t != 0) {
                point_stream_free_col(&mut w.pt_mem_used, pc);
                pc.dropped = true;
                continue;
            }
            let isnull = opt_slice(c.isnull, cnt_u);
            let ivals = if c.kind == SIFT_CELL_INT as i32 { opt_slice(c.i, cnt_u) } else { &[] };
            let strs = if c.kind != SIFT_CELL_INT as i32 { opt_slice(c.s, cnt_u) } else { &[] };
            let slens = if c.kind != SIFT_CELL_INT as i32 { opt_slice(c.slen, cnt_u) } else { &[] };
            for r in 0..cnt_u {
                if isnull.get(r).copied().unwrap_or(false) {
                    continue;
                }
                if pc.n == pc.cap {
                    let nc = (pc.cap * 2).max(256);
                    let add_bytes = ((nc - pc.cap) as usize) * (8 + 4);
                    if w.pt_mem_used + add_bytes > cap_mem {
                        point_stream_free_col(&mut w.pt_mem_used, pc);
                        pc.dropped = true;
                        break;
                    }
                    fn grow_point_buf<T>(
                        cx: Option<&sift_abi::HostMemCtx>,
                        slot: &mut *mut T,
                        nc: usize,
                    ) -> Result<(), SiftError> {
                        unsafe {
                            let bytes = nc * core::mem::size_of::<T>();
                            let p = if !slot.is_null() {
                                sift_f2d_repalloc_huge(
                                    sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(
                                        (*slot).cast(),
                                        bytes / 2,
                                    ))
                                    .ok_or_else(crate::storage::common::oom_err)?,
                                    bytes,
                                )?
                                .into_raw()
                                .cast::<core::ffi::c_void>()
                            } else {
                                sift_f2d_alloc_huge(cx, bytes, false)?.into_raw().cast::<core::ffi::c_void>()
                            };
                            *slot = p.cast();
                            Ok(())
                        }
                    }
                    grow_point_buf(cx.as_ref(), &mut pc.hashes, nc as usize)?;
                    grow_point_buf(cx.as_ref(), &mut pc.refs, nc as usize)?;
                    pc.cap = nc;
                    w.pt_mem_used += add_bytes;
                }
                let h = if c.kind == SIFT_CELL_INT as i32 {
                    point_hash_i64(ivals[r])
                } else {
                    point_hash_bytes(raw_slice(strs[r].cast::<u8>(), slens[r] as usize))
                };
                let idx = pc.n as usize;
                opt_slice_mut(pc.hashes, pc.cap as usize)[idx] = h;
                opt_slice_mut(pc.refs, pc.cap as usize)[idx] = (g << SIFT_POINT_ROW_BITS) | (r as u32);
                pc.n += 1;
            }
        }
        Ok(())
    }
}
pub(crate) fn sift_r3_stream_point_finish(
    w: &mut StreamWriter<'_>,
    part_bytes: u64,
    out: &mut CStringInfoData,
) -> Result<bool, SiftError> {
    unsafe {
        let ng = w.ngranules;
        if !w.want_point
            || w.total_rows < SIFT_POINT_MIN_ROWS
            || ng == 0
            || (ng as u64) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
        {
            return Ok(false);
        }
        let max_cols = limit_of(c"point_cols", SIFT_POINT_MAX_COLS as i64) as usize;
        let npt = w.npt_cols as usize;
        let mut kept = [0usize; SIFT_POINT_MAX_COLS];
        let mut nkeep = 0usize;
        let mut spent = core::mem::size_of::<CPointHdr>() as u64;
        for k in 0..npt {
            if nkeep >= max_cols {
                break;
            }
            let pcr = &w.pt_cols[k];
            if pcr.dropped || pcr.n == 0 {
                continue;
            }
            let cost = sift_r3_saux_point_col_bytes(pcr.n);
            if sift_r3_saux_point_dir_fits(spent, cost, part_bytes, out.len) {
                kept[nkeep] = k;
                nkeep += 1;
                spent += cost;
            }
        }
        if nkeep == 0 {
            return Ok(false);
        }
        let hdr = CPointHdr { magic: SIFT_POINT_MAGIC, version: SIFT_POINT_VERSION, ncols: nkeep as u16 };
        let hsz = core::mem::size_of::<CPointHdr>();
        let csz = core::mem::size_of::<CPointCol>();
        sb_append_raw(out, core::slice::from_ref(&hdr))?;
        host_result!(sift_f2d_gran_sb_spaces(out, (nkeep * csz) as i32))?;
        let mut cols = [CPointCol::default(); SIFT_POINT_MAX_COLS];
        for k in 0..nkeep {
            let pc = &w.pt_cols[kept[k]];
            cols[k].key_kind = pc.key_kind;
            cols[k].nleaves = 1;
            cols[k].leaves = [SIFT_POINT_NO_LEAF; SIFT_POINT_MAX_COMP];
            cols[k].leaves[0] = pc.col;
            let n = pc.n as usize;
            sift_r3_saux_point_col_put(opt_slice(pc.hashes, n), opt_slice(pc.refs, n), &mut *out, &mut cols[k])?;
        }
        let dst = opt_slice_mut(out.data.cast::<u8>(), out.len as usize);
        dst[hsz..hsz + nkeep * csz].copy_from_slice(opt_slice(cols.as_ptr().cast::<u8>(), nkeep * csz));
        Ok(true)
    }
}
pub(crate) fn sift_stream_point_free(w: &mut StreamWriter<'_>) {
    for pc in &mut w.pt_cols[..w.npt_cols as usize] {
        point_stream_free_col(&mut w.pt_mem_used, pc);
    }
}
