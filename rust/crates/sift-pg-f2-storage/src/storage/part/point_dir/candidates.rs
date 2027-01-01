use super::*;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_result_out;
pub unsafe fn sift_point_dir_open(
    p_0: &sift_abi::HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
    p_2: *mut HostMemCtx,
) -> *mut CPointDir {
    unsafe {
        sift_pg_base::pg::frame::pg_result_out(p_0.as_ptr(), core::ptr::null_mut(), |out| {
            let found = sift_rs_point_dir_open(sift_pg_col::host::types::PartReader::borrow(p_0, p_1)?, p_2.as_ref())?;
            *out = found.map_or(core::ptr::null_mut(), |dir| dir.into_raw());
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_point_dir_open<'a>(
    reader: sift_pg_col::host::types::PartReader<'a>,
    cx: Option<&HostMemCtx>,
) -> Result<Option<sift_pg_base::pg::PgBox<'a, CPointDir>>, sift_host::SiftError> {
    unsafe {
        let (rel, part) = (reader.rel, reader.part.raw().as_ptr().cast_const());
        let se = sift_f2d_part_section(part, SEC_POINT);
        if se.is_null() {
            return Ok(None);
        }
        let ser = *se;
        if ser.len < (core::mem::size_of::<CPointHdr>() as u64) {
            return Err(corrupt_err("sift: a point directory is shorter than its header"));
        }
        const HEAD_MAX: usize =
            core::mem::size_of::<CPointHdr>() + SIFT_POINT_MAX_COLS * core::mem::size_of::<CPointCol>();
        let mut head = [0u8; HEAD_MAX];
        let to_read = ser.len.min(HEAD_MAX as u64);
        sift_f2d_part_read_sec_bytes_try(rel, reader.part, &*se, 0, &mut head[..to_read as usize])?;
        let hdr = ptr::read_unaligned(head.as_ptr().cast::<CPointHdr>());
        if hdr.magic != SIFT_POINT_MAGIC {
            return Err(corrupt_err("sift: a point directory has a header that is not one"));
        }
        if hdr.version != SIFT_POINT_VERSION {
            return Ok(None);
        }
        let ncols = usize::from(hdr.ncols);
        if ncols == 0 || ncols > SIFT_POINT_MAX_COLS || ser.len < (8 + ncols * core::mem::size_of::<CPointCol>()) as u64
        {
            return Err(corrupt_err("sift: a point directory has a header that is not one"));
        }
        let pd = pg_alloc(cx, core::mem::size_of::<CPointDir>(), true).cast::<CPointDir>();
        if pd.is_null() {
            return Err(oom_err());
        }
        let pdr = &mut *pd;
        pdr.sec = ser;
        pdr.hdr = hdr;
        sift_pg_base::guard::copy_opt(
            head.as_ptr().add(8),
            pdr.cols.as_mut_ptr().cast::<u8>(),
            ncols * core::mem::size_of::<CPointCol>(),
        );
        for c in &pdr.cols[..ncols] {
            if c.nleaves == 0
                || usize::from(c.nleaves) > SIFT_POINT_MAX_COMP
                || c.log2_buckets < 1
                || c.log2_buckets > 31
                || u64::from(c.off_buckets) + ((1u64 << c.log2_buckets) + 1) * 4 > ser.len
                || u64::from(c.off_entries) + u64::from(c.nentries) * 4 > ser.len
            {
                pg_free(pd.cast::<u8>());
                return Err(corrupt_err("sift: a point directory has a column past its end"));
            }
        }
        Ok(sift_pg_base::pg::PgBox::from_raw(pd))
    }
}
fn leaf_pred<'a>(
    schema: crate::f2::storage::abi::ColSchemaRef<'_>,
    leaf: usize,
    preds: &'a [CColPred],
) -> Option<&'a CColPred> {
    let dr = schema.col(leaf)?;
    let d = ptr::from_ref(dr).cast::<u8>();
    if dr.parent >= 0 || (dr.flags & SIFT_COLD_ASTEXT) != 0 {
        return None;
    }
    unsafe {
        if dr.lane != 0 && !sift_f2d_col_def_net_lane(d.cast()) {
            return None;
        }
        if sift_f2d_col_def_is_wide(d.cast()) {
            return None;
        }
        if dr.store != SIFT_COLS_INT
            && !(dr.store == SIFT_COLS_STR && (dr.r#type == SIFT_COLT_TEXT || dr.r#type == SIFT_COLT_UUID))
        {
            return None;
        }
        for p in preds {
            let p_void = ptr::from_ref(p).cast();
            let und = (crate::host::bindings().agg.sift_f2_undecided)(d.cast(), p_void);
            if p.col == (leaf as c_int)
                && (p.op == (SIFT_COL_CMP_EQ as i32) || p.op == (SIFT_COL_CMP_IN as i32))
                && p.nvals <= (SIFT_POINT_MAX_VALUES as c_int)
                && !und
            {
                return Some(p);
            }
        }
        None
    }
}
fn key_preds<'a>(
    schema: &CSiftColSchema,
    col: &CPointCol,
    preds: &'a [CColPred],
    out: &mut [&'a CColPred; SIFT_POINT_MAX_COMP],
) -> usize {
    let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
    let mut lookups = 1usize;
    for (i, slot) in out.iter_mut().enumerate().take(usize::from(col.nleaves)) {
        let leaf = usize::from(col.leaves[i]);
        let Some(p) = leaf_pred(sv, leaf, preds) else {
            return 0;
        };
        *slot = p;
        let nv = p.nvals.max(1) as usize;
        if nv > SIFT_POINT_MAX_VALUES / lookups {
            return 0;
        }
        lookups *= nv;
    }
    lookups
}
fn cmp_col_val(a: &CColValue, b: &CColValue, is_str: bool) -> Ordering {
    if is_str {
        let c = unsafe {
            sift_f2d_str_cmp(
                core::ptr::with_exposed_provenance::<c_char>(a.v_bits as usize),
                a.len,
                core::ptr::with_exposed_provenance::<c_char>(b.v_bits as usize),
                b.len,
            )
        };
        c.cmp(&0)
    } else {
        a.i64_val().cmp(&b.i64_val())
    }
}
pub unsafe fn sift_point_dir_cands(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    pdr: &CPointDir,
    schema: &sift_abi::handles::SiftColSchema,
    pslice: &[CColPred],
    cx: Option<&HostMemCtx>,
    pc: &mut CPointCands,
) -> bool {
    let part = ptr::from_ref(part);
    unsafe {
        pg_result_out(rel.as_ptr(), false, |found_out| {
            *found_out = false;
            let Some(first) = pslice.first() else { return Ok(()) };
            let mut best_col: Option<&CPointCol> = None;
            let mut best_preds = [first; SIFT_POINT_MAX_COMP];
            let mut best_lookups = 0usize;
            let sch = &*ptr::from_ref(schema).cast::<CSiftColSchema>();
            for c in &pdr.cols[..usize::from(pdr.hdr.ncols)] {
                let mut cur = [first; SIFT_POINT_MAX_COMP];
                let n = key_preds(sch, c, pslice, &mut cur);
                if n > 0 && (best_col.is_none() || n < best_lookups) {
                    best_col = Some(c);
                    best_lookups = n;
                    best_preds = cur;
                }
            }
            let Some(col) = best_col else {
                return Ok(());
            };
            let scols = sch.cols_ptr();
            let is_str = (*scols.add(usize::from(col.leaves[0]))).store == SIFT_COLS_STR;
            let p0 = best_preds[0];
            let pred_idx = ptr::from_ref(p0).offset_from(pslice.as_ptr()) as c_int;
            let mut vals_vec: Vec<CColValue> = Vec::with_capacity(p0.nvals.max(0) as usize);
            for &v in sift_pg_base::guard::opt_slice(p0.vals, p0.nvals.max(0) as usize) {
                if !v.is_null() {
                    vals_vec.push(v);
                }
            }
            sift_host::sort::sort_by(&mut vals_vec[..], &mut |a, b| cmp_col_val(a, b, is_str));
            let mut buckets: Vec<u32> = Vec::with_capacity(best_lookups);
            let mut digit = [0usize; SIFT_POINT_MAX_COMP];
            let nleaves = usize::from(col.nleaves);
            for _ in 0..best_lookups {
                let (mut h, mut ok) = (0u64, true);
                for i in 0..nleaves {
                    let pr = best_preds[i];
                    if pr.nvals <= 0 {
                        ok = false;
                        break;
                    }
                    let v = *pr.vals.add(digit[i]);
                    if v.is_null() {
                        ok = false;
                        break;
                    }
                    let store = (*scols.add(usize::from(col.leaves[i]))).store;
                    let x = if store == SIFT_COLS_INT {
                        point_hash_i64(v.i64_val())
                    } else {
                        let bytes = if v.len == 0 || v.v_bits == 0 {
                            &[]
                        } else {
                            sift_pg_base::guard::opt_slice(
                                core::ptr::with_exposed_provenance::<u8>(v.v_bits as usize),
                                v.len as usize,
                            )
                        };
                        point_hash_bytes(bytes)
                    };
                    h = if i == 0 { x } else { point_hash_combine(h, x) };
                }
                if ok {
                    buckets.push(point_bucket(h, col.log2_buckets));
                }
                for i in (0..nleaves).rev() {
                    let lim = best_preds[i].nvals.max(1) as usize;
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
                sift_f2d_part_read_sec_bytes_try(
                    rel,
                    sift_pg_col::host::types::OpenPart::borrow(part)?,
                    &pdr.sec,
                    u64::from(col.off_buckets) + u64::from(b) * 4,
                    crate::storage::abi::plain::records_as_bytes_mut(&mut range),
                )?;
                if range[0] > range[1] || range[1] > col.nentries {
                    return Err(corrupt_err("sift: a point directory bucket is past its entries"));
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
                    sift_f2d_part_read_sec_bytes_try(
                        rel,
                        sift_pg_col::host::types::OpenPart::borrow(part)?,
                        &pdr.sec,
                        u64::from(col.off_entries) + u64::from(range[0]) * 4,
                        crate::storage::abi::plain::records_as_bytes_mut(&mut refs_vec[old_len..]),
                    )?;
                }
            }
            refs_vec.sort_unstable();
            refs_vec.dedup();
            let vals_buf =
                pg_alloc(cx, vals_vec.len().max(1) * core::mem::size_of::<CColValue>(), false).cast::<CColValue>();
            if vals_buf.is_null() {
                return Err(oom_err());
            }
            sift_pg_base::guard::write_slice(vals_buf, vals_vec.as_ref());
            let ref_buf = if refs_vec.is_empty() {
                ptr::null_mut()
            } else {
                let buf = pg_alloc(cx, refs_vec.len() * 4, false).cast::<u32>();
                if buf.is_null() {
                    return Err(oom_err());
                }
                sift_pg_base::guard::write_slice(buf, refs_vec.as_ref());
                buf
            };
            *pc = CPointCands {
                n: refs_vec.len() as u32,
                _pad0: 0,
                rref: ref_buf,
                pred: ptr::from_ref(p0),
                vals: vals_buf,
                nvals: vals_vec.len() as c_int,
                pred_idx,
                is_str,
                _pad1: [0; 7],
            };
            *found_out = true;
            Ok(())
        })
    }
}
/// Appends the rows that bucket `b` of a key names.
pub(crate) unsafe fn read_bucket(
    rel: &sift_abi::HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
    dir: &CPointDir,
    key: &CPointCol,
    b: u32,
    refs: &mut Vec<u32>,
) -> Result<(), sift_host::SiftError> {
    let rel = ptr::from_ref(rel).cast_mut();
    // SAFETY: both reads fill buffers of the size they ask for, and the caller took `dir` and `key` from `part`.
    unsafe {
        let mut range = [0u32; 2];
        sift_f2d_part_read_sec_bytes_try(
            &*rel,
            sift_pg_col::host::types::OpenPart::borrow(part)?,
            &dir.sec,
            u64::from(key.off_buckets) + u64::from(b) * 4,
            crate::storage::abi::plain::records_as_bytes_mut(&mut range),
        )?;
        if range[0] > range[1] || range[1] > key.nentries {
            return Err(corrupt_err("sift: a point directory bucket is past its entries"));
        }
        let (held, cnt) = (refs.len(), (range[1] - range[0]) as usize);
        if held + cnt > PG_MAX_ALLOC_SIZE / 4 {
            return Err(corrupt_err("sift: the buckets of a point directory name more rows than a lookup holds"));
        }
        if cnt > 0 {
            refs.resize(held + cnt, 0);
            sift_f2d_part_read_sec_bytes_try(
                &*rel,
                sift_pg_col::host::types::OpenPart::borrow(part)?,
                &dir.sec,
                u64::from(key.off_entries) + u64::from(range[0]) * 4,
                crate::storage::abi::plain::records_as_bytes_mut(&mut refs[held..]),
            )?;
        }
        Ok(())
    }
}
fn first_at(refs: &[u32], g: u32) -> usize {
    refs.partition_point(|&r| (r >> SIFT_POINT_ROW_BITS) < g)
}
pub unsafe fn sift_point_cands_rows(pcr: &CPointCands, g: u32, rows: &mut [u16]) -> c_int {
    unsafe {
        let refs = if pcr.n == 0 || pcr.rref.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(pcr.rref, pcr.n as usize)
        };
        let mut n = 0usize;
        let mask = (1u32 << SIFT_POINT_ROW_BITS) - 1;
        for &r in refs[first_at(refs, g)..].iter().take_while(|&&r| (r >> SIFT_POINT_ROW_BITS) == g) {
            if n == rows.len() {
                return -1;
            }
            rows[n] = (r & mask) as u16;
            n += 1;
        }
        n as c_int
    }
}
pub unsafe fn sift_point_cands_next(pcr: &CPointCands, g: u32) -> u32 {
    unsafe {
        let refs = if pcr.n == 0 || pcr.rref.is_null() {
            &[]
        } else {
            sift_pg_base::guard::opt_slice(pcr.rref, pcr.n as usize)
        };
        let i = first_at(refs, g);
        if i < refs.len() { refs[i] >> SIFT_POINT_ROW_BITS } else { u32::MAX }
    }
}
pub unsafe fn sift_point_cands_verify(
    pcr: &CPointCands,
    v: &crate::f2::storage::abi::granule::CGranuleView,
    rows: &mut [u16],
) -> c_int {
    unsafe {
        pg_global::result_out(0, |kept_out| {
            let n_us = rows.len();
            let mut vals = [0i64; SIFT_POINT_ROWS_MAX];
            let mut isnull = [false; SIFT_POINT_ROWS_MAX];
            let mut cells = [CStrCell::default(); SIFT_POINT_ROWS_MAX];
            let col = (&*pcr.pred).col;
            let v_ptr = ptr::from_ref(v).cast();
            sift_pg_base::guard::call_host(|eb| {
                if pcr.is_str {
                    sift_f2d_granule_point_strs_try(
                        v_ptr,
                        col,
                        rows.as_mut_ptr(),
                        n_us as u16,
                        cells.as_mut_ptr().cast(),
                        eb,
                    )
                } else {
                    sift_f2d_granule_point_ints_try(
                        v_ptr,
                        col,
                        rows.as_mut_ptr(),
                        n_us as u16,
                        vals.as_mut_ptr(),
                        isnull.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            let sorted_vals = if pcr.nvals <= 0 || pcr.vals.is_null() {
                &[]
            } else {
                sift_pg_base::guard::opt_slice(pcr.vals, pcr.nvals.max(0) as usize)
            };
            let mut kept = 0usize;
            for j in 0..n_us {
                let val =
                    if pcr.is_str { CColValue::from_cell(&cells[j]) } else { CColValue::from_i64(vals[j], isnull[j]) };
                if !val.is_null() && sorted_vals.binary_search_by(|a| cmp_col_val(a, &val, pcr.is_str)).is_ok() {
                    rows[kept] = rows[j];
                    kept += 1;
                }
            }
            *kept_out = kept as c_int;
            Ok(())
        })
    }
}
