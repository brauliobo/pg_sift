//! Split submodule of `merge`.

use super::*;

pub(super) fn build_str_codec(
    sc: &mut CBuildSharedCodecs,
    m: &MergeColState,
    c: usize,
    tier: c_int,
    compress_alg: c_int,
    framed: bool,
) -> Result<(), SiftError> {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pc = unsafe { &mut *sc.codecs };
    if m.str_p.len() < 64 || m.total_str_bytes < 4096 || m.non_null_count < 64 {
        return Ok(());
    }
    let sample_bytes: u64 = m.str_len.iter().map(|&x| x as u64).sum();
    if sample_bytes == 0 {
        return Ok(());
    }
    let avg_len = m.total_str_bytes / m.non_null_count.max(1);
    let mut fsst_est = u64::MAX;
    if avg_len < 64 {
        let t = scope_alloc(SIFT_FSST_SIZE, false)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_fsst_train(
                t,
                m.str_p.as_ptr(),
                m.str_len.as_ptr(),
                m.str_p.len() as c_int,
                ptr::null_mut(),
            );
        }
        let mut tmp = [0u8; 1024];
        let mut coded = 0u64;
        for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            coded += unsafe { sift_fsst_encode(t, sp, sl, tmp.as_mut_ptr()) } as u64;
        }
        let mut table = CStringInfoData {
            data: ptr::null_mut(),
            len: 0,
            maxlen: 0,
            cursor: 0,
            pad: 0,
        };
        sb_init(&mut table)?;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st = unsafe { sift_r3_fsst_put_table_try(&mut table, t, &mut eb) };
        if st != SiftStatus::Ok {
            sb_free(&mut table);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(t) };
            return Err(err_from_buf(st, &eb));
        }
        fsst_est = (table.len as u64) + m.total_str_bytes * coded / sample_bytes;
        if coded * 100 <= sample_bytes * 82 && fsst_est < m.total_str_bytes * 88 / 100 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *pc.fsst.add(c) = t;
                *pc.raw.add(c) = table.data.cast::<u8>();
                *pc.rawlen.add(c) = table.len as u32;
            }
        } else {
            sb_free(&mut table);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { scope_free(t) };
        }
    }
    if tier == SIFT_TIER_COLD_L2
        && !framed
        && compress_alg >= 0
        && compress_alg != SIFT_CC_ALG_LZ4 as c_int
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        && unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) }
        && m.total_str_bytes >= 32768
    {
        // SAFETY: reads `zstd_dict_bytes` limit via `sift_host_limit_get`.
        let zlim = unsafe { sift_host_limit_get(c"zstd_dict_bytes".as_ptr(), 16_384) } as u64;
        let dict_cap =
            zlim.min((SIFT_ZSTD_DICT_MIN_BYTES as u64).max(m.total_str_bytes / 16)) as usize;
        let dict = scope_alloc(dict_cap.max(1), false)?.cast::<u8>();
        let mut sbuf = Vec::new();
        let mut sizes = Vec::with_capacity(m.str_p.len());
        for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
            sizes.push(sl as usize);
            if sl > 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                sbuf.extend_from_slice(unsafe {
                    slice::from_raw_parts(sp.cast::<u8>(), sl as usize)
                });
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let zlen = unsafe {
            sift_r3_p1_zstd_train_dict(
                dict,
                dict_cap,
                sbuf.as_ptr().cast(),
                sizes.as_ptr(),
                sizes.len() as u32,
            )
        };
        if zlen >= SIFT_ZSTD_DICT_MIN_BYTES {
            let mut cb: *mut c_void = ptr::null_mut();
            let mut cdict: *mut c_void = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_p1_cdict_in(sc.cx, dict.cast(), zlen, &mut cb, &mut cdict, &mut eb)
            };
            if st != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { scope_free(dict.cast()) };
                return Err(err_from_buf(st, &eb));
            }
            if !cdict.is_null() {
                let mut raw = Vec::new();
                for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
                    if raw.len() >= 16384 {
                        break;
                    }
                    if sl > 0 {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        raw.extend_from_slice(unsafe {
                            slice::from_raw_parts(sp.cast::<u8>(), sl as usize)
                        });
                    }
                }
                let bcap =
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, sample_bytes as usize) };
                let mut bout = vec![0u8; bcap.max(1)];
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let with_d = unsafe {
                    sift_r3_p1_zstd_compress_zdict(
                        cdict,
                        raw.as_ptr().cast(),
                        raw.len(),
                        bout.as_mut_ptr().cast(),
                        bcap,
                    )
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let plain = unsafe {
                    host_colz_compress(
                        SIFT_CC_ALG_ZSTD as c_int,
                        SIFT_ZSTD_L2_LEVEL,
                        raw.as_ptr().cast(),
                        raw.len(),
                        bout.as_mut_ptr().cast(),
                        bcap,
                    )
                };
                let est_d =
                    (zlen as u64) + m.total_str_bytes * (with_d as u64) / (raw.len().max(1) as u64);
                if with_d > 0
                    && plain > 0
                    && with_d * 100 <= plain * 92
                    && (fsst_est == u64::MAX || est_d * 100 < fsst_est * 90)
                {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        *pc.fsst.add(c) = ptr::null_mut();
                        *pc.cdict.add(c) = cdict;
                        *pc.raw.add(c) = dict;
                        *pc.rawlen.add(c) = zlen as u32;
                    }
                    pc.nentries += 1;
                    return Ok(());
                }
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_r3_p1_cdict_disown(cb, cdict) };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(dict.cast()) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !unsafe { (*pc.raw.add(c)).is_null() } {
        pc.nentries += 1;
    }
    Ok(())
}

pub(crate) fn p1_build_shared_codecs_impl(
    f: &CF2Rel,
    tier: c_int,
    local_sums: *const *const CP1WorkerSummary,
    blobs: *const *const c_void,
    blob_lens: *const usize,
    n: c_int,
) -> Result<*mut CBuildSharedCodecs, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old = unsafe { sift_r3_mcxt_current() };
    // SAFETY: creates temporary merge and shared-codecs contexts.
    let (tmp, sc_cx) = unsafe {
        crate::f2::storage::codec::p1::wire::rb_ctx_create_pair(
            old,
            c"sift f2 p1 merge",
            c"sift f2 shared codecs",
            false,
            sift_r3_p1_mem_delete_release,
        )?
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(tmp);
    }
    let res: Result<*mut CBuildSharedCodecs, SiftError> = (|| {
        let nc = (f.ncols as usize).max(1);
        let mut mc: Vec<MergeColState> = (0..nc)
            .map(|c| {
                // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                let mut acc: CP1ColSummary = unsafe { core::mem::zeroed() };
                acc.dict_max = SIFT_P1_GLOBAL_DICT_CAP as u32;
                acc.dict_bytes_max = SIFT_P1_GLOBAL_BYTES_CAP as u32;
                let (kind, hint, group1, astext) = if c < f.ncols as usize {
                    let h = if !f.spec.hints.is_null() {
                        // SAFETY: `c < f.ncols`.
                        unsafe { *f.spec.hints.add(c) }
                    } else {
                        SIFT_CHINT_AUTO
                    };
                    // SAFETY: `c < f.ncols`.
                    let kind = unsafe { *f.kinds.add(c) } as u8;
                    // SAFETY: `c < f.ncols`.
                    let group1 = if !f.parent.is_null() && unsafe { *f.parent.add(c) } >= 0 {
                        // SAFETY: `c < f.ncols`.
                        (unsafe { *f.parent.add(c) } + 1) as u8
                    } else {
                        0
                    };
                    (
                        kind,
                        h & !SIFT_CHINT_ASTEXT,
                        group1,
                        (h & SIFT_CHINT_ASTEXT) != 0,
                    )
                } else {
                    (0, 0, 0, false)
                };
                MergeColState {
                    kind,
                    hint,
                    group1,
                    astext,
                    dict_overflow: false,
                    has_exc: false,
                    any_key_present: false,
                    any_key_absent: false,
                    has_int_range: false,
                    int_overflow: false,
                    int_ndist: 0,
                    int_min: 0,
                    int_max: 0,
                    int_seen: [0; SIFT_P1_INT_CARD_CAP],
                    non_null_count: 0,
                    total_str_bytes: 0,
                    hll: [0; 64],
                    dict_acc: acc,
                    str_p: Vec::new(),
                    str_len: Vec::new(),
                    str_tag: Vec::new(),
                    str_bytes: 0,
                    f8: Vec::new(),
                }
            })
            .collect();

        let mut total_rows = 0u64;
        let mut preagg_rb: *mut CRowBuf = ptr::null_mut();
        for i in 0..n as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !local_sums.is_null() && !unsafe { (*local_sums.add(i)).is_null() } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let ls = unsafe { &**local_sums.add(i) };
                total_rows += ls.total_rows;
                merge_from_local(&mut mc, ls, SIFT_P1_STR_SAMPLES, SIFT_P1_F8_SAMPLES)?;
                if preagg_rb.is_null()
                    && !ls.preagg_rb.is_null()
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    && unsafe { (*ls.preagg_rb).n } > 0
                {
                    preagg_rb = ls.preagg_rb;
                }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            } else if !blobs.is_null() && !unsafe { (*blobs.add(i)).is_null() } {
                merge_from_blob(
                    &mut mc,
                    f.ncols as usize,
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *blobs.add(i) },
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { *blob_lens.add(i) },
                    &mut total_rows,
                    SIFT_P1_STR_SAMPLES,
                    SIFT_P1_F8_SAMPLES,
                )?;
            }
        }

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            let _ = sift_r3_mcxt_switch(sc_cx);
        }
        let sc_ptr = scope_alloc(core::mem::size_of::<CBuildSharedCodecs>(), true)?
            .cast::<CBuildSharedCodecs>();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sc = unsafe { &mut *sc_ptr };
        sc.cx = sc_cx;
        sc.ncols = f.ncols;
        sc.dicts = scope_alloc(nc * core::mem::size_of::<*mut CR3DictEnc>(), true)?.cast();
        sc.dict_hash = scope_alloc(nc * core::mem::size_of::<CDictLookup>(), true)?.cast();
        sc.promos = scope_alloc(nc * core::mem::size_of::<CColPromo>(), true)?.cast();
        sc.codecs = scope_alloc(core::mem::size_of::<CPartCodecs>(), true)?.cast();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*sc.codecs).ncols = f.ncols;
            (*sc.codecs).fsst = scope_alloc(nc * core::mem::size_of::<*mut c_void>(), true)?.cast();
            (*sc.codecs).cdict =
                scope_alloc(nc * core::mem::size_of::<*mut c_void>(), true)?.cast();
            (*sc.codecs).raw = scope_alloc(nc * core::mem::size_of::<*mut u8>(), true)?.cast();
            (*sc.codecs).rawlen = scope_alloc(nc * 4, true)?.cast();
        }
        sc.int_card = scope_alloc(nc, true)?.cast();
        sc.total_rows = total_rows;
        sc.non_null = scope_alloc(nc * 8, true)?.cast();
        sc.scope_cols = scope_alloc(nc * core::mem::size_of::<CP1ScopeCol>(), true)?.cast();

        for (c, m) in mc.iter().enumerate().take(f.ncols as usize) {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let scol = unsafe { &mut *sc.scope_cols.add(c) };
            let ndv = p1_hll_estimate_impl(m.hll.as_ptr());
            if m.kind == (SIFT_CELL_INT as u8) && m.group1 == 0 {
                let ic = if m.int_overflow {
                    ndv.max((SIFT_P1_INT_CARD_CAP + 1) as u64).min(255) as u8
                } else {
                    m.int_ndist
                };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *sc.int_card.add(c) = ic };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *sc.non_null.add(c) = m.non_null_count };
            scol.dict_overflow =
                m.dict_overflow || (m.kind == (SIFT_CELL_STR as u8) && m.hint != SIFT_CHINT_AUTO);
            scol.has_exc = m.has_exc;
            scol.any_key_present = m.any_key_present;
            scol.any_key_absent = m.any_key_absent;
            scol.has_int_range = m.has_int_range;
            scol.int_overflow = m.int_overflow;
            scol.int_ndist = m.int_ndist;
            scol.int_min = m.int_min;
            scol.int_max = m.int_max;
            if m.int_ndist > 0 {
                scol.int_seen[..m.int_ndist as usize]
                    .copy_from_slice(&m.int_seen[..m.int_ndist as usize]);
            }
            if m.kind == (SIFT_CELL_STR as u8) && m.hint == SIFT_CHINT_AUTO {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *sc.dicts.add(c) = build_shared_dict(m, scol)? };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dptr = unsafe { *sc.dicts.add(c) };
            let skip_promo = !dptr.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && unsafe { (*dptr).n } <= SIFT_PAG_DIST_BM_BITS as u32
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                && unsafe { sift_r3_p1_preagg_decl_distinct(f.spec.preagg_decl, c as c_int) };
            if m.kind == (SIFT_CELL_STR as u8) && m.astext && m.str_p.len() >= 64 && !skip_promo {
                let col_in = CColIn {
                    kind: SIFT_CELL_STR as i32,
                    _pad0: 0,
                    i: ptr::null(),
                    f: ptr::null(),
                    s: m.str_p.as_ptr(),
                    slen: m.str_len.as_ptr(),
                    isnull: ptr::null(),
                    tag: m.str_tag.as_ptr(),
                    hint: m.hint,
                    _pad1: 0,
                    scale: 0,
                    _pad2: 0,
                    group1: m.group1 as u16,
                    _pad3: 0,
                    eoff: ptr::null(),
                    _res0: ptr::null(),
                    _res1: ptr::null(),
                    dcode: ptr::null(),
                    pdict: ptr::null(),
                    astext: true,
                    _tail: [0; 15],
                };
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        sift_r3_p1_promo_infer_try(
                            &col_in,
                            m.str_p.len() as c_int,
                            sc.promos.add(c),
                            &mut ok,
                            eb,
                        )
                    }
                })?;
                if ok {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe {
                        (*sc.promos.add(c)).col = c as u16;
                        *sc.dicts.add(c) = ptr::null_mut();
                    }
                    sc.npromo += 1;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let dptr2 = unsafe { *sc.dicts.add(c) };
            if !dptr2.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                build_dict_lookup(unsafe { &*dptr2 }, unsafe { &mut *sc.dict_hash.add(c) })?;
            }
            if m.kind == (SIFT_CELL_STR as u8)
                && dptr2.is_null()
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                && unsafe { (*sc.promos.add(c)).kind } == SIFT_PROMO_NONE
                && (m.hint == SIFT_CHINT_AUTO || m.astext)
            {
                let framed = f.spec.ncol_ids > 0 && tier_is_cold(tier);
                build_str_codec(sc, m, c, tier, f.spec.compress_alg, framed)?;
            }
            if c < 64
                && m.group1 == 0
                && !m.astext
                && (m.kind == (SIFT_CELL_INT as u8)
                    || (m.kind == (SIFT_CELL_STR as u8)
                        && (m.hint == SIFT_CHINT_AUTO || m.hint == SIFT_CHINT_UUID)))
            {
                if m.non_null_count >= total_rows / 2 && ndv >= m.non_null_count / 4 {
                    sc.point_dir_colmask |= 1u64 << c;
                }
                if ndv >= 65 {
                    sc.skip_colmask |= 1u64 << c;
                }
            }
        }

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if !preagg_rb.is_null() && unsafe { (*preagg_rb).n } >= 64 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let prb = unsafe { &mut *preagg_rb };
            // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
            let mut cols: Vec<CColIn> = vec![unsafe { core::mem::zeroed() }; nc];
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let srows = unsafe { sift_rowbuf_rows(prb, cols.as_mut_ptr(), &f.spec) };
            let gstart = [0i32, prb.n];
            let mut sdicts_owned: Vec<Option<(Box<CR3DictEnc>, Vec<u32>)>> =
                (0..nc).map(|_| None).collect();
            let mut sdicts_ptrs: Vec<*const CR3DictEnc> = vec![ptr::null(); nc];
            for c in 0..f.ncols as usize {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let dptr = unsafe { *sc.dicts.add(c) };
                if !dptr.is_null() {
                    let nv = rowbuf_values(prb, c) as usize;
                    let mut rcodes = vec![0u32; nv.max(1)];
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let isnull = unsafe { *prb.isnull.add(c) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sv = unsafe { *prb.s.add(c) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let sl = unsafe { *prb.slen.add(c) };
                    for (i, rc_slot) in rcodes.iter_mut().enumerate().take(nv) {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        *rc_slot = if !isnull.is_null() && unsafe { *isnull.add(i) } {
                            0
                        } else {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            shared_dict_code_impl(sc, c, unsafe { *sv.add(i) }, unsafe {
                                *sl.add(i)
                            })?
                        };
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let mut dc = Box::new(unsafe { *dptr });
                    dc.row_codes = rcodes.as_mut_ptr();
                    dc.nrows = nv as c_int;
                    sdicts_ptrs[c] = &*dc;
                    sdicts_owned[c] = Some((dc, rcodes));
                }
            }
            let mut has_plan = false;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe {
                sift_r3_p1_preagg_v2_plan_try(
                    &srows,
                    sdicts_ptrs.as_ptr(),
                    gstart.as_ptr(),
                    1,
                    sc.preagg_plan.as_mut_ptr().cast(),
                    &mut has_plan,
                    &mut eb,
                )
            };
            drop(sdicts_owned);
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            sc.has_preagg_plan = has_plan;
        }
        build_dictsec(sc, f, tier)?;
        Ok(sc_ptr)
    })();

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        let _ = sift_r3_mcxt_switch(old);
        sift_r3_p1_mem_delete_release(tmp);
        sift_r3_p1_mem_trim_if_free(1024 * 1024);
    }
    if res.is_err() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_r3_p1_mem_delete_release(sc_cx) };
    }
    res
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_p1_build_shared_codecs(
    f: *const CF2Rel,
    tier: c_int,
    local_sums: *const *const CP1WorkerSummary,
    blobs: *const *const c_void,
    blob_lens: *const usize,
    n: c_int,
    out: *mut *mut CBuildSharedCodecs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let sc =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            p1_build_shared_codecs_impl(unsafe { &*f }, tier, local_sums, blobs, blob_lens, n)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = sc };
        Ok(())
    })
}
