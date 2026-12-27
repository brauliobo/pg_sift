use super::*;

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_skip_query`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_skip_query(
    r: *const CSkipReader,
    def: *const c_void,
    p: *const CColPred,
    dict: *const CDictPredCache,
    ps: *mut c_void,
    out_q: *mut *mut CSkipQuery,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        *out_q = ptr::null_mut();
        if r.is_null() || def.is_null() || p.is_null() {
            return Ok(());
        }
        let pr = &*p;
        if !sift_f2d_col_def_is_net_or_usable(def)
            || matches!(
                pr.op as u32,
                SIFT_COL_CMP_ISNULL
                    | SIFT_COL_CMP_NOTNULL
                    | SIFT_COL_CMP_SHAPE
                    | SIFT_COL_CMP_KEY_EXISTS
                    | SIFT_COL_CMP_JSON_TYPE
            )
        {
            return Ok(());
        }
        let rr = &*r;
        let q = pg_alloc(ptr::null_mut(), core::mem::size_of::<CSkipQuery>(), true)
            .cast::<CSkipQuery>();
        if q.is_null() {
            return Err(oom_err());
        }
        let qr = &mut *q;
        qr.p = p;
        qr.ent = [-1; SKIP_NKINDS + 1];
        let point = pr.op == (SIFT_COL_CMP_EQ as i32) || pr.op == (SIFT_COL_CMP_IN as i32);
        let store = sift_f2d_col_def_store(def);

        if store == (SIFT_COLS_INT as i32) {
            if pr.op < (SIFT_COL_CMP_EQ as i32) || pr.op > (SIFT_COL_CMP_NOTIN as i32) {
                return Ok(());
            }
            qr.is_int = true;
            qr.ent[SkipKind::IntBitset64 as usize] = find_entry(rr, pr.col, SkipKind::IntBitset64);
            qr.ent[SkipKind::ExactSet as usize] = find_entry(rr, pr.col, SkipKind::ExactSet);
            if (pr.op == (SIFT_COL_CMP_IN as i32) || pr.op == (SIFT_COL_CMP_NOTIN as i32))
                && (qr.ent[SkipKind::IntBitset64 as usize] >= 0
                    || qr.ent[SkipKind::ExactSet as usize] >= 0)
            {
                sift_f2d_pred_i64_set_try(ps, p.cast::<c_void>(), &mut qr.ivals, &mut qr.nivals)?;
                if qr.ivals.is_null() {
                    return Ok(());
                }
            }
            if point && (pr.nvals as usize) <= SKIP_BLOOM_MAX_PROBES {
                qr.ent[SkipKind::BloomSb as usize] = find_entry(rr, pr.col, SkipKind::BloomSb);
                if qr.ent[SkipKind::BloomSb as usize] >= 0 {
                    let nv = pr.nvals.max(0) as usize;
                    let hashes = pg_alloc(ptr::null_mut(), nv.max(1) * 8, false).cast::<u64>();
                    if hashes.is_null() {
                        return Err(oom_err());
                    }
                    let vals = slice::from_raw_parts(pr.vals, nv);
                    for (j, v) in vals.iter().enumerate() {
                        *hashes.add(j) = skip_hash_i64(v.v_bits as i64);
                    }
                    qr.hashes = hashes;
                    qr.nhashes = nv as u32;
                }
            }
        } else if store == (SIFT_COLS_STR as i32) {
            let undecided = sift_f2d_undecided(def, p.cast::<c_void>());
            if !dict.is_null()
                && (pr.op <= (SIFT_COL_CMP_NOTIN as i32)
                    || pr.op == (SIFT_COL_CMP_IPREFIX as i32)
                    || pr.op == (SIFT_COL_CMP_IEQ as i32)
                    || pr.op == (SIFT_COL_CMP_IIN as i32)
                    || (colop_scans(pr.op) && !colop_is_ext(pr.op))
                    || pr.op == (SIFT_COL_CMP_PREFIX as i32))
                && !undecided
            {
                qr.ent[SkipKind::DictBitset as usize] =
                    find_entry(rr, pr.col, SkipKind::DictBitset);
                if qr.ent[SkipKind::DictBitset as usize] >= 0 {
                    qr.dict = dict;
                }
            }
            if point && !undecided {
                qr.ent[SkipKind::ExactSet as usize] = find_entry(rr, pr.col, SkipKind::ExactSet);
                if (pr.nvals as usize) <= SKIP_BLOOM_MAX_PROBES {
                    qr.ent[SkipKind::BloomSb as usize] = find_entry(rr, pr.col, SkipKind::BloomSb);
                }
                let nv = pr.nvals.max(0) as usize;
                let hashes = pg_alloc(ptr::null_mut(), nv.max(1) * 8, false).cast::<u64>();
                if hashes.is_null() {
                    return Err(oom_err());
                }
                let vals = slice::from_raw_parts(pr.vals, nv);
                for (j, v) in vals.iter().enumerate() {
                    let sptr = v.v_bits as usize as *const u8;
                    let sbytes = if v.len == 0 || sptr.is_null() {
                        &[]
                    } else {
                        slice::from_raw_parts(sptr, v.len as usize)
                    };
                    *hashes.add(j) = skip_hash_bytes(sbytes);
                }
                qr.hashes = hashes;
                qr.nhashes = nv as u32;
            }
            let tri_ok = if pr.op == (SIFT_COL_CMP_ICONTAINS as i32) {
                pr.nvals == 1 && !sift_f2d_collation_undecided(p.cast::<c_void>())
            } else {
                matches!(
                    pr.op as u32,
                    SIFT_COL_CMP_EQ
                        | SIFT_COL_CMP_PREFIX
                        | SIFT_COL_CMP_CONTAINS
                        | SIFT_COL_CMP_SUFFIX
                ) && !undecided
            };
            if tri_ok {
                qr.ent[SkipKind::TrigramSb as usize] = find_entry(rr, pr.col, SkipKind::TrigramSb);
            }
            if qr.ent[SkipKind::TrigramSb as usize] >= 0 && pr.nvals > 0 && !pr.vals.is_null() {
                let v0 = &*pr.vals;
                let sptr = v0.v_bits as usize as *const u8;
                let sbytes = if v0.len == 0 || sptr.is_null() {
                    &[]
                } else {
                    slice::from_raw_parts(sptr, v0.len as usize)
                };
                qr.ntri = windows(
                    sbytes,
                    pr.op == (SIFT_COL_CMP_ICONTAINS as i32),
                    &mut qr.tri,
                );
                if qr.ntri == 0 {
                    qr.ent[SkipKind::TrigramSb as usize] = -1;
                }
            }
        }
        if qr.nhashes > 1 {
            let hs = slice::from_raw_parts_mut(qr.hashes, qr.nhashes as usize);
            hs.sort_unstable();
        }
        if qr.ent[1..=SKIP_NKINDS].iter().any(|&e| e >= 0) {
            *out_q = q;
        }
        Ok(())
    }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_skip_probe_kind`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_skip_probe_kind(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    r: *mut CSkipReader,
    q: *const CSkipQuery,
    g: u32,
    no_nulls: bool,
    kind_out: *mut c_int,
    verdict_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_pg_base::guard::write_opt(kind_out, 0);
        let (rr, qr) = (&mut *r, &*q);
        let mut out = SIFT_SKIP_MAY_MATCH;
        let ng = rr.h.ngranules;
        for k in 1..=SKIP_NKINDS {
            let e = qr.ent[k];
            if e < 0 {
                continue;
            }
            let eu = e as usize;
            let (d, m) = (*rr.desc.add(eu), &mut *rr.meta.add(eu));
            if m.off.is_null() {
                let bytes = ((ng as usize) + 1) * 4 + (ng as usize);
                let mem = pg_alloc(rr.cx, bytes, false);
                if mem.is_null() {
                    return Err(oom_err());
                }

                crate::f2::storage::part::base::read::part_read_section_bytes_impl(
                    rel,
                    part,
                    &rr.sec,
                    u64::from(d.meta_off),
                    bytes as u64,
                    mem.cast::<c_void>(),
                )?;
                m.off = mem.cast::<u32>();
                m.flags = mem.add(((ng as usize) + 1) * 4);
            }
            let fl = *m.flags.add(g as usize);
            if fl == SKIP_GRAN_EMPTY {
                if !kind_out.is_null() {
                    *kind_out = c_int::from(d.kind);
                }
                *verdict_out = SIFT_SKIP_PRUNE;
                return Ok(());
            }
            if fl != SKIP_GRAN_PRESENT {
                continue;
            }
            let (g_from, g_to) = (*m.off.add(g as usize), *m.off.add((g + 1) as usize));
            let data_off = u64::from(d.data_off);
            let from = data_off + u64::from(g_from);
            let to = data_off + u64::from(g_to);
            let len = to.saturating_sub(from);
            if to <= from || to > rr.sec.len || (len as usize) > PG_MAX_ALLOC_SIZE {
                return Err(corrupt_err(
                    "A payload of the skipping indexes of the part lies outside it.",
                ));
            }
            let pay_ptr = if (len as usize) > SKIP_SPAN_BYTES {
                if len > rr.buf_cap {
                    rr.buf = if rr.buf.is_null() {
                        pg_alloc(rr.cx, len as usize, false)
                    } else {
                        sift_host_realloc(
                            rr.buf.cast::<c_void>(),
                            ptr::null_mut(),
                            len as usize,
                            ptr::null_mut(),
                        )
                        .cast::<u8>()
                    };
                    if rr.buf.is_null() {
                        return Err(oom_err());
                    }
                    rr.buf_cap = len;
                }

                crate::f2::storage::part::base::read::part_read_section_bytes_impl(
                    rel,
                    part,
                    &rr.sec,
                    from,
                    len,
                    rr.buf.cast::<c_void>(),
                )?;
                rr.buf.cast_const()
            } else {
                let sp = &mut rr.span[eu % SKIP_SPAN_SLOTS];
                if sp.bytes.is_null() {
                    sp.bytes = pg_alloc(rr.cx, SKIP_SPAN_BYTES, false);
                    if sp.bytes.is_null() {
                        return Err(oom_err());
                    }
                }
                if from < sp.from || to > sp.to {
                    let mut end = to;
                    let lim = (g + 4).min(ng);
                    for j in (g + 2)..=lim {
                        let next = data_off + u64::from(*m.off.add(j as usize));
                        if next < end
                            || (next - from) > (SKIP_SPAN_BYTES as u64)
                            || next > rr.sec.len
                        {
                            break;
                        }
                        end = next;
                    }

                    crate::f2::storage::part::base::read::part_read_section_bytes_impl(
                        rel,
                        part,
                        &rr.sec,
                        from,
                        end - from,
                        sp.bytes.cast::<c_void>(),
                    )?;
                    sp.from = from;
                    sp.to = end;
                }
                sp.bytes.add((from - sp.from) as usize).cast_const()
            };
            let pay = slice::from_raw_parts(pay_ptr, len as usize);
            let v = judge(qr, &d, pay, no_nulls);
            if v == SIFT_SKIP_PRUNE {
                if !kind_out.is_null() {
                    *kind_out = c_int::from(d.kind);
                }
                *verdict_out = v;
                return Ok(());
            }
            if v == SIFT_SKIP_ALL_MATCH {
                out = v;
            }
        }
        *verdict_out = out;
        Ok(())
    }
}
