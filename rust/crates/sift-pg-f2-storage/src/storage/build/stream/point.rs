//! Submodule `point` of `stream_aux_ffi`.

use crate::storage::build::stream::*;
use sift_pg_base::host_result;

fn stream_skip_finish_impl(
    w: &CStreamWriterPtr,
    aux: *const c_void,
    out: &mut CPartBuf,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let budget = sift_r3_saux_skip_budget(aux);
        let nstreams = *w.nskip_streams();
        if !w.want_skip() || nstreams == 0 || (budget == 0 && !w.has_explicit_skip()) {
            return Ok(false);
        }
        let off_max = sift_host_limit_get(c"skip_off_max".as_ptr(), i64::from(u32::MAX)) as u64;
        let mut auto_cap = 0u64;
        let mut exp_cap = 0u64;
        sift_r3_saux_skip_caps(budget, off_max, &mut auto_cap, &mut exp_cap);
        let streams_ptr = *w.skip_streams();
        let mut list: Vec<*mut CSkipStreamCol> =
            (0..nstreams as usize).map(|i| streams_ptr.add(i)).collect();
        list.sort_by(|&a, &b| {
            let (xa, xb) = (&*a, &*b);
            xa.col.cmp(&xb.col).then_with(|| xa.kind.cmp(&xb.kind))
        });
        let ng = w.ngranules();
        let h = CSkipIndexHeader {
            magic: SIFT_SKIP_MAGIC,
            version: SIFT_SKIP_VERSION,
            _pad0: 0,
            nentries: 0,
            ngranules: ng,
            _rest: [0; 4],
        };
        let at = core::mem::size_of::<CSkipIndexHeader>() as u64
            + (nstreams as u64) * (core::mem::size_of::<CSkipColDesc>() as u64);
        let meta = maxalign_u64(((ng as u64) + 1) * 4 + (ng as u64));
        let mut desc = vec![CSkipColDesc::default(); nstreams as usize];
        let mut body = core::mem::zeroed::<CPartBuf>();
        let mut auto_used = 0u64;
        let mut kept = 0usize;
        let mut eb = SiftErrBuf::zeroed();
        for sp in list {
            let s = &mut *sp;
            if s.data.len == 0 {
                continue;
            }
            if s.is_explicit {
                if at + body.len + meta + s.data.len > exp_cap {
                    continue;
                }
            } else if at + auto_used + meta + s.data.len > auto_cap
                || at + body.len + meta + s.data.len > off_max
                || at + body.len + meta + s.data.len > exp_cap
            {
                continue;
            } else {
                auto_used += meta + s.data.len;
            }
            skip_stream_ensure_gcap(s, ng)?;
            let entry_start = body.len;
            desc[kept] = CSkipColDesc {
                col: s.col,
                kind: s.kind,
                flags: if s.is_explicit {
                    SIFT_SKIP_DESC_EXPLICIT
                } else {
                    0
                },
                param: s.param,
                _pad: 0,
                meta_off: (at + body.len) as u32,
                data_off: (at + body.len + meta) as u32,
            };
            kept += 1;
            let mut off = 0u64;
            for g in 0..=ng as usize {
                let off32 = off as u32;
                let st = sift_r3_part_buf_append(&mut body, (&raw const off32).cast(), 4, &mut eb);
                if st != SiftStatus::Ok {
                    sift_r3_saux_part_buf_free(&mut body);
                    return Err(err_from_buf(st, &eb));
                }
                if g < ng as usize && *s.flags.add(g) == SIFT_SKIP_GRAN_PRESENT {
                    off += (*s.plen.add(g)) as u64;
                }
            }
            if off != s.data.len {
                sift_r3_saux_part_buf_free(&mut body);
                return Err(invalid_err("sift: stream skip payload offset sum mismatch"));
            }
            let st1 = sift_r3_part_buf_append(&mut body, s.flags.cast(), ng as u64, &mut eb);
            let st2 = if st1 == SiftStatus::Ok {
                sift_f2d_gran_part_buf_pad8(&mut body, &mut eb)
            } else {
                st1
            };
            if st2 != SiftStatus::Ok || body.len != entry_start + meta {
                sift_r3_saux_part_buf_free(&mut body);
                return Err(if st2 != SiftStatus::Ok {
                    err_from_buf(st2, &eb)
                } else {
                    invalid_err("sift: stream skip metadata size mismatch")
                });
            }
            let st3 = sift_r3_part_buf_append(&mut body, s.data.data.cast(), s.data.len, &mut eb);
            if st3 != SiftStatus::Ok {
                sift_r3_saux_part_buf_free(&mut body);
                return Err(err_from_buf(st3, &eb));
            }
        }
        if kept == 0 {
            sift_r3_saux_part_buf_free(&mut body);
            return Ok(false);
        }

        host_result!(sift_r3_saux_skip_write_section(
            out,
            &h,
            desc.as_ptr(),
            nstreams,
            kept as c_int,
            &mut body
        ))?;
        Ok(true)
    }
}

fn point_stream_free_col(w: &CStreamWriterPtr, pc: &mut CPointStreamCol) {
    if pc.cap == 0 {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        scope_free(pc.hashes);
        scope_free(pc.refs);
        *w.pt_mem_used() -= (pc.cap as usize) * (8 + 4);
    }
    pc.hashes = ptr::null_mut();
    pc.refs = ptr::null_mut();
    pc.n = 0;
    pc.cap = 0;
}

fn point_stream_init(w: &CStreamWriterPtr, gcols: *const CColIn) {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let max_pt_cols =
            sift_host_limit_get(c"point_cols".as_ptr(), SIFT_POINT_MAX_COLS as i64) as c_int;
        *w.point_inited() = true;
        if !w.want_point() {
            return;
        }
        let f = w.f();
        let shared = w.shared();
        for c in 0..f.ncols as usize {
            if *w.npt_cols() >= max_pt_cols {
                break;
            }
            let col = &*gcols.add(c);
            let ci = c as c_int;
            if ci + 1 == f.spec.time_col
                || ci + 1 == f.spec.time_cols[0]
                || ci + 1 == f.spec.time_cols[1]
                || (f.spec.nsort != 0 && c == (*f.spec.sort_cols) as usize)
            {
                continue;
            }
            if col_in_key_leaf(col)
                || col.group1 != 0
                || !col.eoff.is_null()
                || !col_in_promo(col).is_null()
                || col.astext
            {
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
            if !shared.is_null() && c < 64 && ((*shared).point_dir_colmask & (1u64 << c)) == 0 {
                continue;
            }
            let kk = if col.kind == SIFT_CELL_INT as i32 {
                SIFT_PK_INT64
            } else if col.hint == SIFT_CHINT_UUID {
                SIFT_PK_UUID16
            } else {
                SIFT_PK_TEXT
            };
            let idx = (*w.npt_cols()) as usize;

            *w.pt_cols().add(idx) = CPointStreamCol {
                col: c as u16,
                key_kind: kk,
                dropped: false,
                _pad0: 0,
                hashes: ptr::null_mut(),
                refs: ptr::null_mut(),
                n: 0,
                cap: 0,
            };
            *w.npt_cols() = (idx + 1) as c_int;
        }
    }
}

fn stream_point_add_impl(
    w: &CStreamWriterPtr,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if !*w.point_inited() {
            point_stream_init(w, gcols);
        }
        let npt = *w.npt_cols();
        if !w.want_point() || npt == 0 {
            return Ok(());
        }
        let cx = w.cx();
        let cap_mem = w.pt_mem_cap();
        for k in 0..npt as usize {
            let pc = &mut *w.pt_cols().add(k);
            if pc.dropped {
                continue;
            }
            let c = &*gcols.add(pc.col as usize);
            if !c.tag.is_null() {
                for r in 0..cnt as usize {
                    if *c.tag.add(r) != 0 {
                        point_stream_free_col(w, pc);
                        pc.dropped = true;
                        break;
                    }
                }
                if pc.dropped {
                    continue;
                }
            }
            for r in 0..cnt as usize {
                if !c.isnull.is_null() && *c.isnull.add(r) {
                    continue;
                }
                if pc.n == pc.cap {
                    let nc = (pc.cap * 2).max(256);
                    let add_bytes = ((nc - pc.cap) as usize) * (8 + 4);
                    if (*w.pt_mem_used()) + add_bytes > cap_mem {
                        point_stream_free_col(w, pc);
                        pc.dropped = true;
                        break;
                    }
                    unsafe fn grow_point_buf<T>(
                        cx: *mut sift_abi::HostMemCtx,
                        slot: &mut *mut T,
                        nc: usize,
                    ) -> Result<(), SiftError> {
                        let mut eb = SiftErrBuf::zeroed();
                        let bytes = nc * core::mem::size_of::<T>();
                        let p = if !slot.is_null() {
                            // SAFETY: reallocates existing huge buffer.
                            unsafe { sift_r3_rb_repalloc_huge((*slot).cast(), bytes, &mut eb) }
                        } else {
                            // SAFETY: allocates initial huge buffer in `cx`.
                            unsafe { sift_r3_rb_alloc(cx, bytes, false, true, &mut eb) }
                        };
                        if p.is_null() {
                            return Err(err_from_buf(status_from_eb(&eb, SiftStatus::ErrOom), &eb));
                        }
                        *slot = p.cast();
                        Ok(())
                    }

                    grow_point_buf(cx, &mut pc.hashes, nc as usize)?;
                    grow_point_buf(cx, &mut pc.refs, nc as usize)?;

                    pc.cap = nc;
                    *w.pt_mem_used() += add_bytes;
                }
                let h = if c.kind == SIFT_CELL_INT as i32 {
                    sift_sbbf_hash_i64(*c.i.add(r))
                } else {
                    sift_sbbf_hash_bytes((*c.s.add(r)).cast(), *c.slen.add(r))
                };

                *pc.hashes.add(pc.n as usize) = h;
                *pc.refs.add(pc.n as usize) = (g << SIFT_POINT_ROW_BITS) | (r as u32);

                pc.n += 1;
            }
        }
        Ok(())
    }
}

fn stream_point_finish_impl(
    w: &CStreamWriterPtr,
    part_bytes: u64,
    out: &mut CStringInfoData,
) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let ng = w.ngranules();
        if !w.want_point()
            || w.total_rows() < SIFT_POINT_MIN_ROWS
            || ng == 0
            || (ng as u64) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
        {
            return Ok(false);
        }
        let max_cols =
            sift_host_limit_get(c"point_cols".as_ptr(), SIFT_POINT_MAX_COLS as i64) as usize;
        let npt = (*w.npt_cols()) as usize;
        let mut kept = [ptr::null_mut::<CPointStreamCol>(); SIFT_POINT_MAX_COLS];
        let mut nkeep = 0usize;
        let mut spent = core::mem::size_of::<CPointHdr>() as u64;
        for k in 0..npt {
            if nkeep >= max_cols {
                break;
            }
            let pc = w.pt_cols().add(k);
            let pcr = &*pc;
            if pcr.dropped || pcr.n == 0 {
                continue;
            }
            let cost = sift_r3_saux_point_col_bytes(pcr.n);
            if sift_r3_saux_point_dir_fits(spent, cost, part_bytes, out.len) {
                kept[nkeep] = pc;
                nkeep += 1;
                spent += cost;
            }
        }
        if nkeep == 0 {
            return Ok(false);
        }
        let hdr = CPointHdr {
            magic: SIFT_POINT_MAGIC,
            version: SIFT_POINT_VERSION,
            ncols: nkeep as u16,
        };
        let hsz = core::mem::size_of::<CPointHdr>();
        let csz = core::mem::size_of::<CPointCol>();
        sb_append_raw(out, (&raw const hdr).cast::<u8>(), hsz)?;
        host_result!(sift_f2d_gran_sb_spaces(out, (nkeep * csz) as c_int))?;
        let mut cols = [CPointCol::default(); SIFT_POINT_MAX_COLS];
        for k in 0..nkeep {
            let pc = &mut *kept[k];
            cols[k].key_kind = pc.key_kind;
            cols[k].nleaves = 1;
            cols[k].leaves = [SIFT_POINT_NO_LEAF; SIFT_POINT_MAX_COMP];
            cols[k].leaves[0] = pc.col;
            sift_r3_saux_point_col_put(pc.hashes, pc.refs, pc.n, out, &mut cols[k])?;
        }

        ptr::copy_nonoverlapping(
            cols.as_ptr().cast::<u8>(),
            out.data.cast::<u8>().add(hsz),
            nkeep * csz,
        );

        Ok(true)
    }
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_stream_point_free(w: *mut c_void) {
    let wp = CStreamWriterPtr(w.cast::<u8>());
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let npt = unsafe { *wp.npt_cols() };
    for k in 0..npt as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        point_stream_free_col(&wp, unsafe { &mut *wp.pt_cols().add(k) });
    }
}

// ---- Throwing entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stream_km_add(
    w: *mut c_void,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), sift_host::SiftError> {
    stream_km_add_impl(&CStreamWriterPtr(w.cast::<u8>()), gcols, cnt)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stream_skip_add(
    w: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), SiftError> {
    stream_skip_add_impl(&CStreamWriterPtr(w.cast::<u8>()), g, gcols, cnt)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stream_skip_finish(
    w: *mut c_void,
    aux: *const c_void,
    out: *mut CPartBuf,
    ok_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let ok = stream_skip_finish_impl(&CStreamWriterPtr(w.cast::<u8>()), aux, &mut *out)?;
        *ok_out = ok;
        Ok(())
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stream_point_add(
    w: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
) -> Result<(), sift_host::SiftError> {
    stream_point_add_impl(&CStreamWriterPtr(w.cast::<u8>()), g, gcols, cnt)
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe fn sift_r3_stream_point_finish(
    w: *mut c_void,
    part_bytes: u64,
    out: &mut CStringInfoData,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let ok = stream_point_finish_impl(&CStreamWriterPtr(w.cast::<u8>()), part_bytes, &mut *out)?;
    *ok_out = ok;
    Ok(())
}
