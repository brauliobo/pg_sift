//! Submodule `point` of `stream_aux_ffi`.

use super::*;

fn stream_skip_finish_impl(
    w: &CStreamWriterPtr,
    aux: *const c_void,
    out: &mut CPartBuf,
) -> Result<bool, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let budget = unsafe { sift_r3_saux_skip_budget(aux) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nstreams = unsafe { *w.nskip_streams() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.want_skip() }
        || nstreams == 0
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        || (budget == 0 && !unsafe { w.has_explicit_skip() })
    {
        return Ok(false);
    }
    // SAFETY: reads `skip_off_max` limit via `sift_host_limit_get`.
    let off_max =
        unsafe { sift_host_limit_get(c"skip_off_max".as_ptr(), i64::from(u32::MAX)) } as u64;
    let mut auto_cap = 0u64;
    let mut exp_cap = 0u64;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_saux_skip_caps(budget, off_max, &mut auto_cap, &mut exp_cap) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let streams_ptr = unsafe { *w.skip_streams() };
    let mut list: Vec<*mut CSkipStreamCol> = (0..nstreams as usize)
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        .map(|i| unsafe { streams_ptr.add(i) })
        .collect();
    list.sort_by(|&a, &b| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xa = unsafe { &*a };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xb = unsafe { &*b };
        xa.col.cmp(&xb.col).then_with(|| xa.kind.cmp(&xb.kind))
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ng = unsafe { w.ngranules() };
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
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut body = unsafe { core::mem::zeroed::<CPartBuf>() };
    let mut auto_used = 0u64;
    let mut kept = 0usize;
    let mut eb = SiftErrBuf::zeroed();
    for sp in list {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &mut *sp };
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_part_buf_append(&mut body, (&off32 as *const u32).cast(), 4, &mut eb)
            };
            if st != SiftStatus::Ok {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_saux_part_buf_free(&mut body) };
                return Err(err_from_buf(st, &eb));
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if g < ng as usize && unsafe { *s.flags.add(g) } == SIFT_SKIP_GRAN_PRESENT {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                off += unsafe { *s.plen.add(g) } as u64;
            }
        }
        if off != s.data.len {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_saux_part_buf_free(&mut body) };
            return Err(invalid_err("sift: stream skip payload offset sum mismatch"));
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st1 = unsafe { sift_r3_part_buf_append(&mut body, s.flags.cast(), ng as u64, &mut eb) };
        let st2 = if st1 == SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2d_gran_part_buf_pad8(&mut body, &mut eb) }
        } else {
            st1
        };
        if st2 != SiftStatus::Ok || body.len != entry_start + meta {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_saux_part_buf_free(&mut body) };
            return Err(if st2 != SiftStatus::Ok {
                err_from_buf(st2, &eb)
            } else {
                invalid_err("sift: stream skip metadata size mismatch")
            });
        }
        let st3 =
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_part_buf_append(&mut body, s.data.data.cast(), s.data.len, &mut eb) };
        if st3 != SiftStatus::Ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_r3_saux_part_buf_free(&mut body) };
            return Err(err_from_buf(st3, &eb));
        }
    }
    if kept == 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_saux_part_buf_free(&mut body) };
        return Ok(false);
    }
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_r3_saux_skip_write_section(
                out,
                &h,
                desc.as_ptr(),
                nstreams,
                kept as c_int,
                &mut body,
                eb,
            )
        }
    })?;
    Ok(true)
}

fn point_stream_free_col(w: &CStreamWriterPtr, pc: &mut CPointStreamCol) {
    if pc.cap == 0 {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        scope_free(pc.hashes.cast());
        scope_free(pc.refs.cast());
        *w.pt_mem_used() -= (pc.cap as usize) * (8 + 4);
    }
    pc.hashes = ptr::null_mut();
    pc.refs = ptr::null_mut();
    pc.n = 0;
    pc.cap = 0;
}

fn point_stream_init(w: &CStreamWriterPtr, gcols: *const CColIn) {
    // SAFETY: reads `point_cols` limit via `sift_host_limit_get`.
    let max_pt_cols =
        unsafe { sift_host_limit_get(c"point_cols".as_ptr(), SIFT_POINT_MAX_COLS as i64) } as c_int;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *w.point_inited() = true };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.want_point() } {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let f = unsafe { w.f() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let shared = unsafe { w.shared() };
    for c in 0..f.ncols as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *w.npt_cols() } >= max_pt_cols {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let col = unsafe { &*gcols.add(c) };
        let ci = c as c_int;
        if ci + 1 == f.spec.time_col
            || ci + 1 == f.spec.time_cols[0]
            || ci + 1 == f.spec.time_cols[1]
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            || (f.spec.nsort != 0 && c == unsafe { *f.spec.sort_cols } as usize)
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
        if !shared.is_null()
            && c < 64
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            && (unsafe { (*shared).point_dir_colmask } & (1u64 << c)) == 0
        {
            continue;
        }
        let kk = if col.kind == SIFT_CELL_INT as i32 {
            SIFT_PK_INT64
        } else if col.hint == SIFT_CHINT_UUID {
            SIFT_PK_UUID16
        } else {
            SIFT_PK_TEXT
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let idx = unsafe { *w.npt_cols() } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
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
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { *w.point_inited() } {
        point_stream_init(w, gcols);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let npt = unsafe { *w.npt_cols() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.want_point() } || npt == 0 {
        return Ok(());
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cx = unsafe { w.cx() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cap_mem = unsafe { w.pt_mem_cap() };
    for k in 0..npt as usize {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { &mut *w.pt_cols().add(k) };
        if pc.dropped {
            continue;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let c = unsafe { &*gcols.add(pc.col as usize) };
        if !c.tag.is_null() {
            for r in 0..cnt as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { *c.tag.add(r) } != 0 {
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !c.isnull.is_null() && unsafe { *c.isnull.add(r) } {
                continue;
            }
            if pc.n == pc.cap {
                let nc = (pc.cap * 2).max(256);
                let add_bytes = ((nc - pc.cap) as usize) * (8 + 4);
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { *w.pt_mem_used() } + add_bytes > cap_mem {
                    point_stream_free_col(w, pc);
                    pc.dropped = true;
                    break;
                }
                unsafe fn grow_point_buf<T>(
                    cx: *mut c_void,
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
                // SAFETY: grows hash and ref buffers to `nc` entries.
                unsafe {
                    grow_point_buf(cx, &mut pc.hashes, nc as usize)?;
                    grow_point_buf(cx, &mut pc.refs, nc as usize)?;
                }
                pc.cap = nc;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *w.pt_mem_used() += add_bytes };
            }
            let h = if c.kind == SIFT_CELL_INT as i32 {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_sbbf_hash_i64(*c.i.add(r)) }
            } else {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_sbbf_hash_bytes((*c.s.add(r)).cast(), *c.slen.add(r)) }
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *pc.hashes.add(pc.n as usize) = h;
                *pc.refs.add(pc.n as usize) = (g << SIFT_POINT_ROW_BITS) | (r as u32);
            }
            pc.n += 1;
        }
    }
    Ok(())
}

fn stream_point_finish_impl(
    w: &CStreamWriterPtr,
    part_bytes: u64,
    out: &mut CStringInfoData,
) -> Result<bool, SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let ng = unsafe { w.ngranules() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { w.want_point() }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        || unsafe { w.total_rows() } < SIFT_POINT_MIN_ROWS
        || ng == 0
        || (ng as u64) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
    {
        return Ok(false);
    }
    // SAFETY: reads `point_cols` limit via `sift_host_limit_get`.
    let max_cols =
        unsafe { sift_host_limit_get(c"point_cols".as_ptr(), SIFT_POINT_MAX_COLS as i64) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let npt = unsafe { *w.npt_cols() } as usize;
    let mut kept = [ptr::null_mut::<CPointStreamCol>(); SIFT_POINT_MAX_COLS];
    let mut nkeep = 0usize;
    let mut spent = core::mem::size_of::<CPointHdr>() as u64;
    for k in 0..npt {
        if nkeep >= max_cols {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { w.pt_cols().add(k) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pcr = unsafe { &*pc };
        if pcr.dropped || pcr.n == 0 {
            continue;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cost = unsafe { sift_r3_saux_point_col_bytes(pcr.n) };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        if unsafe { sift_r3_saux_point_dir_fits(spent, cost, part_bytes, out.len) } {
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
    sb_append_raw(out, (&hdr as *const CPointHdr).cast::<u8>(), hsz)?;
    crate::guard::host_try(|eb| {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2d_gran_sb_spaces(out, (nkeep * csz) as c_int, eb) }
    })?;
    let mut cols = [CPointCol::default(); SIFT_POINT_MAX_COLS];
    for k in 0..nkeep {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pc = unsafe { &mut *kept[k] };
        cols[k].key_kind = pc.key_kind;
        cols[k].nleaves = 1;
        cols[k].leaves = [SIFT_POINT_NO_LEAF; SIFT_POINT_MAX_COMP];
        cols[k].leaves[0] = pc.col;
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { sift_r3_saux_point_col_put(pc.hashes, pc.refs, pc.n, out, &mut cols[k], eb) }
        })?;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        ptr::copy_nonoverlapping(
            cols.as_ptr().cast::<u8>(),
            out.data.cast::<u8>().add(hsz),
            nkeep * csz,
        );
    }
    Ok(true)
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_stream_point_free(w: *mut c_void) {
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
pub unsafe extern "C" fn sift_r3_stream_km_add(
    w: *mut c_void,
    gcols: *const CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        stream_km_add_impl(&CStreamWriterPtr(w.cast::<u8>()), gcols, cnt)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stream_skip_add(
    w: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        stream_skip_add_impl(&CStreamWriterPtr(w.cast::<u8>()), g, gcols, cnt)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stream_skip_finish(
    w: *mut c_void,
    aux: *const c_void,
    out: *mut CPartBuf,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let ok =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            stream_skip_finish_impl(&CStreamWriterPtr(w.cast::<u8>()), aux, unsafe { &mut *out })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stream_point_add(
    w: *mut c_void,
    g: u32,
    gcols: *const CColIn,
    cnt: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        stream_point_add_impl(&CStreamWriterPtr(w.cast::<u8>()), g, gcols, cnt)
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_stream_point_finish(
    w: *mut c_void,
    part_bytes: u64,
    out: *mut CStringInfoData,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ok = stream_point_finish_impl(&CStreamWriterPtr(w.cast::<u8>()), part_bytes, unsafe {
            &mut *out
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *ok_out = ok };
        Ok(())
    })
}
