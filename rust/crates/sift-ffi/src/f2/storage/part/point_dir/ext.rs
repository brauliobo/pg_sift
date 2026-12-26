use super::*;

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_point_dir_open`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_point_dir_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_dir_open(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *mut HostMemCtx,
) -> *mut CPointDir {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_rs_point_dir_open(p_0, p_1, p_2, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_point_dir_open(
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut HostMemCtx,
    out_ptr: *mut *mut CPointDir,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = ptr::null_mut() };
        // SAFETY: looks up `SEC_POINT`.
        let se = unsafe { sift_f2d_part_section(part, SEC_POINT) };
        if se.is_null() {
            return Ok(());
        }
        // SAFETY: `se` is readable.
        let ser = unsafe { *se };
        if ser.len < (core::mem::size_of::<CPointHdr>() as u64) {
            return Err(corrupt_err(
                "sift: a point directory is shorter than its header",
            ));
        }
        const HEAD_MAX: usize = core::mem::size_of::<CPointHdr>()
            + SIFT_POINT_MAX_COLS * core::mem::size_of::<CPointCol>();
        let mut head = [0u8; HEAD_MAX];
        let to_read = ser.len.min(HEAD_MAX as u64);
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads header prefix under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                se,
                0,
                to_read,
                head.as_mut_ptr().cast::<c_void>(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `head` holds at least 8 bytes.
        let hdr = unsafe { ptr::read_unaligned(head.as_ptr().cast::<CPointHdr>()) };
        if hdr.magic != SIFT_POINT_MAGIC {
            return Err(corrupt_err(
                "sift: a point directory has a header that is not one",
            ));
        }
        if hdr.version != SIFT_POINT_VERSION {
            return Ok(());
        }
        let ncols = usize::from(hdr.ncols);
        if ncols == 0
            || ncols > SIFT_POINT_MAX_COLS
            || ser.len < (8 + ncols * core::mem::size_of::<CPointCol>()) as u64
        {
            return Err(corrupt_err(
                "sift: a point directory has a header that is not one",
            ));
        }
        // SAFETY: allocates `SiftPointDir` in `cx`.
        let pd =
            unsafe { pg_alloc(cx, core::mem::size_of::<CPointDir>(), true) }.cast::<CPointDir>();
        if pd.is_null() {
            return Err(oom_err());
        }
        // SAFETY: initializes `pd`.
        let pdr = unsafe { &mut *pd };
        pdr.sec = ser;
        pdr.hdr = hdr;
        // SAFETY: copies `ncols` `CPointCol` descriptors.
        unsafe {
            ptr::copy_nonoverlapping(
                head.as_ptr().add(8),
                pdr.cols.as_mut_ptr().cast::<u8>(),
                ncols * core::mem::size_of::<CPointCol>(),
            );
        }
        for c in &pdr.cols[..ncols] {
            if c.nleaves == 0
                || usize::from(c.nleaves) > SIFT_POINT_MAX_COMP
                || c.log2_buckets < 1
                || c.log2_buckets > 31
                || u64::from(c.off_buckets) + ((1u64 << c.log2_buckets) + 1) * 4 > ser.len
                || u64::from(c.off_entries) + u64::from(c.nentries) * 4 > ser.len
            {
                // SAFETY: frees partially validated `pd`.
                unsafe { pg_free(pd.cast::<c_void>()) };
                return Err(corrupt_err(
                    "sift: a point directory has a column past its end",
                ));
            }
        }
        // SAFETY: `out_ptr` is writable.
        unsafe { *out_ptr = pd };
        Ok(())
    })
}

unsafe fn leaf_pred(
    schema: &CSiftColSchema,
    leaf: usize,
    preds: &[CColPred],
) -> Option<*const CColPred> {
    // SAFETY: `leaf < schema.ncols`.
    let dr = unsafe { &*schema.cols.add(leaf) };
    let d = ptr::from_ref(dr).cast::<c_void>();
    if dr.parent >= 0 || (dr.flags & SIFT_COLD_ASTEXT) != 0 {
        return None;
    }
    // SAFETY: C-ABI pointers and verified offsets.
    if dr.lane != 0 && !unsafe { sift_f2d_col_def_net_lane(d) } {
        return None;
    }
    // SAFETY: C-ABI pointers and verified offsets.
    if unsafe { sift_f2d_col_def_is_wide(d) } {
        return None;
    }
    if dr.store != SIFT_COLS_INT
        && !(dr.store == SIFT_COLS_STR
            && (dr.r#type == SIFT_COLT_TEXT || dr.r#type == SIFT_COLT_UUID))
    {
        return None;
    }
    for p in preds {
        let p_void = ptr::from_ref(p).cast::<c_void>();
        // SAFETY: checks whether predicate is undecided for column `d`.
        let und = unsafe { sift_f2d_undecided(d, p_void) };
        if p.col == (leaf as c_int)
            && (p.op == (SIFT_COLOP_EQ as i32) || p.op == (SIFT_COLOP_IN as i32))
            && p.nvals <= (SIFT_POINT_MAX_VALUES as c_int)
            && !und
        {
            return Some(ptr::from_ref(p));
        }
    }
    None
}

unsafe fn key_preds(
    schema: &CSiftColSchema,
    col: &CPointCol,
    preds: &[CColPred],
    out: &mut [*const CColPred; SIFT_POINT_MAX_COMP],
) -> usize {
    let ncols = schema.ncols as usize;
    let mut lookups = 1usize;
    for (i, slot) in out.iter_mut().enumerate().take(usize::from(col.nleaves)) {
        let leaf = usize::from(col.leaves[i]);
        let Some(p) = (if leaf < ncols {
            // SAFETY: `leaf < ncols`.
            unsafe { leaf_pred(schema, leaf, preds) }
        } else {
            None
        }) else {
            return 0;
        };
        *slot = p;
        // SAFETY: `p` is valid.
        let nv = unsafe { (*p).nvals }.max(1) as usize;
        if nv > SIFT_POINT_MAX_VALUES / lookups {
            return 0;
        }
        lookups *= nv;
    }
    lookups
}

fn cmp_col_val(a: &CColValue, b: &CColValue, is_str: bool) -> Ordering {
    if is_str {
        // SAFETY: compares byte strings via `sift_f2_str_cmp`.
        let c = unsafe {
            sift_f2d_str_cmp(
                a.v_bits as usize as *const c_char,
                a.len,
                b.v_bits as usize as *const c_char,
                b.len,
            )
        };
        c.cmp(&0)
    } else {
        a.i64_val().cmp(&b.i64_val())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_point_dir_cands`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_point_dir_cands`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_dir_cands(
    p_0: *mut c_void,
    p_1: *const c_void,
    p_2: *const CPointDir,
    p_3: *const c_void,
    p_4: *const CColPred,
    p_5: c_int,
    p_6: *mut HostMemCtx,
    p_7: *mut CPointCands,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_rs_point_dir_cands(p_0, p_1, p_2, p_3, p_4, p_5, p_6, p_7, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_point_dir_cands(
    rel: *mut c_void,
    part: *const c_void,
    pd: *const CPointDir,
    schema: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    cx: *mut HostMemCtx,
    pc: *mut CPointCands,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `found_out` is writable.
        unsafe { *found_out = false };
        // SAFETY: `pd` is valid.
        let pdr = unsafe { &*pd };
        let pslice = if npreds <= 0 || preds.is_null() {
            &[]
        } else {
            // SAFETY: `preds` holds `npreds` entries.
            unsafe { slice::from_raw_parts(preds, npreds as usize) }
        };
        let mut best_col: Option<&CPointCol> = None;
        let mut best_preds = [ptr::null::<CColPred>(); SIFT_POINT_MAX_COMP];
        let mut best_lookups = 0usize;
        // SAFETY: `schema` points to a valid `SiftColSchema`.
        let sch = unsafe { &*schema.cast::<CSiftColSchema>() };
        for c in &pdr.cols[..usize::from(pdr.hdr.ncols)] {
            let mut cur = [ptr::null::<CColPred>(); SIFT_POINT_MAX_COMP];
            // SAFETY: checks schema + predicates.
            let n = unsafe { key_preds(sch, c, pslice, &mut cur) };
            if n > 0 && (best_col.is_none() || n < best_lookups) {
                best_col = Some(c);
                best_lookups = n;
                best_preds = cur;
            }
        }
        let Some(col) = best_col else {
            return Ok(());
        };
        let scols = sch.cols;
        // SAFETY: `col.leaves[0] < sch.ncols`.
        let is_str = unsafe { (*scols.add(usize::from(col.leaves[0]))).store } == SIFT_COLS_STR;
        // SAFETY: `best_preds[0]` points into `preds`.
        let p0 = unsafe { &*best_preds[0] };
        // SAFETY: C-ABI pointers and verified offsets.
        let pred_idx = unsafe { best_preds[0].offset_from(preds) } as c_int;
        let mut vals_vec: Vec<CColValue> = Vec::with_capacity(p0.nvals.max(0) as usize);
        for j in 0..(p0.nvals.max(0) as usize) {
            // SAFETY: `j < p0.nvals`.
            let v = unsafe { *p0.vals.add(j) };
            if !v.is_null() {
                vals_vec.push(v);
            }
        }
        vals_vec.sort_by(|a, b| cmp_col_val(a, b, is_str));

        let mut buckets: Vec<u32> = Vec::with_capacity(best_lookups);
        let mut digit = [0usize; SIFT_POINT_MAX_COMP];
        let nleaves = usize::from(col.nleaves);
        for _ in 0..best_lookups {
            let mut h = 0u64;
            let mut ok = true;
            for i in 0..nleaves {
                // SAFETY: `best_preds[i]` is valid and `digit[i] < nvals`.
                let pr = unsafe { &*best_preds[i] };
                if pr.nvals <= 0 {
                    ok = false;
                    break;
                }
                // SAFETY: `digit[i] < pr.nvals`.
                let v = unsafe { *pr.vals.add(digit[i]) };
                if v.is_null() {
                    ok = false;
                    break;
                }
                // SAFETY: `col.leaves[i] < sch.ncols`.
                let store = unsafe { (*scols.add(usize::from(col.leaves[i]))).store };
                let x = if store == SIFT_COLS_INT {
                    point_hash_i64(v.i64_val())
                } else {
                    let bytes = if v.len == 0 || v.v_bits == 0 {
                        &[]
                    } else {
                        // SAFETY: `v.v_bits` is `*const u8` of `v.len` bytes.
                        unsafe {
                            slice::from_raw_parts(v.v_bits as usize as *const u8, v.len as usize)
                        }
                    };
                    point_hash_bytes(bytes)
                };
                h = if i == 0 { x } else { point_hash_combine(h, x) };
            }
            if ok {
                buckets.push(point_bucket(h, col.log2_buckets));
            }
            for i in (0..nleaves).rev() {
                // SAFETY: `best_preds[i]` is valid.
                let lim = unsafe { (*best_preds[i]).nvals }.max(1) as usize;
                digit[i] += 1;
                if digit[i] < lim {
                    break;
                }
                digit[i] = 0;
            }
        }
        buckets.sort_unstable();
        buckets.dedup();

        let max_refs = PG_MAX_ALLOC_SIZE / 4;
        let mut refs_vec: Vec<u32> = Vec::new();
        for b in buckets {
            let mut range = [0u32; 2];
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: reads 2-u32 bucket range under SIFT_HOST_TRY.
            let st = unsafe {
                sift_f2d_part_read_sec_bytes_try(
                    rel,
                    part,
                    &pdr.sec,
                    u64::from(col.off_buckets) + u64::from(b) * 4,
                    8,
                    range.as_mut_ptr().cast::<c_void>(),
                    &mut eb,
                )
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if range[0] > range[1] || range[1] > col.nentries {
                return Err(corrupt_err(
                    "sift: a point directory bucket is past its entries",
                ));
            }
            let cnt = (range[1] - range[0]) as usize;
            if refs_vec.len() + cnt > max_refs {
                return Err(corrupt_err(
                    "sift: the buckets of a point directory name more rows than a lookup holds",
                ));
            }
            if cnt > 0 {
                let old_len = refs_vec.len();
                refs_vec.resize(old_len + cnt, 0);
                let mut reb = SiftErrBuf::zeroed();
                // SAFETY: reads `cnt` u32 refs under SIFT_HOST_TRY.
                let rst = unsafe {
                    sift_f2d_part_read_sec_bytes_try(
                        rel,
                        part,
                        &pdr.sec,
                        u64::from(col.off_entries) + u64::from(range[0]) * 4,
                        (cnt as u64) * 4,
                        refs_vec[old_len..].as_mut_ptr().cast::<c_void>(),
                        &mut reb,
                    )
                };
                if rst != SiftStatus::Ok {
                    return Err(err_from_buf(rst, &reb));
                }
            }
        }
        refs_vec.sort_unstable();
        refs_vec.dedup();

        // SAFETY: allocates `pc->vals` in `cx`.
        let vals_buf = unsafe {
            pg_alloc(
                cx,
                vals_vec.len().max(1) * core::mem::size_of::<CColValue>(),
                false,
            )
        }
        .cast::<CColValue>();
        if vals_buf.is_null() {
            return Err(oom_err());
        }
        if !vals_vec.is_empty() {
            // SAFETY: copies sorted values.
            unsafe { ptr::copy_nonoverlapping(vals_vec.as_ptr(), vals_buf, vals_vec.len()) };
        }
        let ref_buf = if refs_vec.is_empty() {
            ptr::null_mut()
        } else {
            // SAFETY: allocates `pc->ref` in `cx`.
            let buf = unsafe { pg_alloc(cx, refs_vec.len() * 4, false) }.cast::<u32>();
            if buf.is_null() {
                return Err(oom_err());
            }
            // SAFETY: copies deduplicated refs.
            unsafe { ptr::copy_nonoverlapping(refs_vec.as_ptr(), buf, refs_vec.len()) };
            buf
        };
        // SAFETY: populates `pc` and `*found_out`.
        unsafe {
            *pc = CPointCands {
                n: refs_vec.len() as u32,
                _pad0: 0,
                rref: ref_buf,
                pred: best_preds[0],
                vals: vals_buf,
                nvals: vals_vec.len() as c_int,
                pred_idx,
                is_str,
                _pad1: [0; 7],
            };
            *found_out = true;
        }
        Ok(())
    })
}

fn first_at(refs: &[u32], g: u32) -> usize {
    refs.partition_point(|&r| (r >> SIFT_POINT_ROW_BITS) < g)
}

/// # Safety
/// `pc` is readable; `rows` holds `cap` writable u16s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_cands_rows(
    pc: *const CPointCands,
    g: u32,
    rows: *mut u16,
    cap: c_int,
) -> c_int {
    // SAFETY: `pc` is readable.
    let pcr = unsafe { &*pc };
    let refs = if pcr.n == 0 || pcr.rref.is_null() {
        &[]
    } else {
        // SAFETY: `pcr.rref` holds `pcr.n` u32s.
        unsafe { slice::from_raw_parts(pcr.rref, pcr.n as usize) }
    };
    let mut i = first_at(refs, g);
    let mut n: c_int = 0;
    let mask = (1u32 << SIFT_POINT_ROW_BITS) - 1;
    while i < refs.len() && (refs[i] >> SIFT_POINT_ROW_BITS) == g {
        if n == cap {
            return -1;
        }
        // SAFETY: `n < cap`.
        unsafe { *rows.add(n as usize) = (refs[i] & mask) as u16 };
        n += 1;
        i += 1;
    }
    n
}

/// # Safety
/// `pc` is readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_cands_next(pc: *const CPointCands, g: u32) -> u32 {
    // SAFETY: `pc` is readable.
    let pcr = unsafe { &*pc };
    let refs = if pcr.n == 0 || pcr.rref.is_null() {
        &[]
    } else {
        // SAFETY: `pcr.rref` holds `pcr.n` u32s.
        unsafe { slice::from_raw_parts(pcr.rref, pcr.n as usize) }
    };
    let i = first_at(refs, g);
    if i < refs.len() {
        refs[i] >> SIFT_POINT_ROW_BITS
    } else {
        u32::MAX
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_point_cands_verify`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_point_cands_verify`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_cands_verify(
    p_0: *const CPointCands,
    p_1: *const c_void,
    p_2: *mut u16,
    p_3: c_int,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_rs_point_cands_verify(p_0, p_1, p_2, p_3, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_point_cands_verify(
    pc: *const CPointCands,
    v: *const c_void,
    rows: *mut u16,
    n: c_int,
    kept_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pc` is readable.
        let pcr = unsafe { &*pc };
        let n_us = n.max(0) as usize;
        let mut vals = [0i64; SIFT_POINT_ROWS_MAX];
        let mut isnull = [false; SIFT_POINT_ROWS_MAX];
        let mut cells = [CStrCell::default(); SIFT_POINT_ROWS_MAX];
        // SAFETY: `pcr.pred` is valid.
        let col = unsafe { (*pcr.pred).col };
        let mut eb = SiftErrBuf::zeroed();
        let st = if pcr.is_str {
            // SAFETY: decodes point strings under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_granule_point_strs_try(
                    v,
                    col,
                    rows,
                    n_us as u16,
                    cells.as_mut_ptr().cast::<c_void>(),
                    &mut eb,
                )
            }
        } else {
            // SAFETY: decodes point ints under SIFT_HOST_TRY.
            unsafe {
                sift_f2d_granule_point_ints_try(
                    v,
                    col,
                    rows,
                    n_us as u16,
                    vals.as_mut_ptr(),
                    isnull.as_mut_ptr(),
                    &mut eb,
                )
            }
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let sorted_vals = if pcr.nvals <= 0 || pcr.vals.is_null() {
            &[]
        } else {
            // SAFETY: `pcr.vals` holds `pcr.nvals` sorted entries.
            unsafe { slice::from_raw_parts(pcr.vals, pcr.nvals as usize) }
        };
        let mut kept = 0usize;
        for j in 0..n_us {
            let val = if pcr.is_str {
                CColValue::from_str_ptr(cells[j].p, cells[j].len, cells[j].isnull)
            } else {
                CColValue::from_i64(vals[j], isnull[j])
            };
            if !val.is_null()
                && sorted_vals
                    .binary_search_by(|a| cmp_col_val(a, &val, pcr.is_str))
                    .is_ok()
            {
                // SAFETY: `kept <= j < n_us`.
                unsafe { *rows.add(kept) = *rows.add(j) };
                kept += 1;
            }
        }
        // SAFETY: `kept_out` is writable.
        unsafe { *kept_out = kept as c_int };
        Ok(())
    })
}
