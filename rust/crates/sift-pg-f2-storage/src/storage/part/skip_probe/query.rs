use super::*;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in, context_ptr};
pub fn sift_rs_skip_query<'a>(
    rr: &'a CSkipReader,
    def: &sift_pg_base::abi::sift_types::SiftColDef,
    pr: &CColPred,
    dict: Option<&'a CDictPredCache>,
    ps: Option<&'a sift_abi::handles::SiftPredSet>,
) -> Result<Option<sift_pg_base::pg::PgBox<'a, CSkipQuery>>, sift_host::SiftError> {
    unsafe {
        if !sift_f2d_col_def_is_net_or_usable(ptr::from_ref(def).cast())
            || matches!(
                pr.op as u32,
                SIFT_COL_CMP_ISNULL
                    | SIFT_COL_CMP_NOTNULL
                    | SIFT_COL_CMP_SHAPE
                    | SIFT_COL_CMP_KEY_EXISTS
                    | SIFT_COL_CMP_JSON_TYPE
            )
        {
            return Ok(None);
        }

        let q = alloc_typed::<CSkipQuery>(1, true)?;

        let mut query = sift_pg_base::pg::PgBox::from_raw(q).ok_or_else(oom_err)?;
        let qr = &mut *query;
        qr.ent = [-1; SKIP_NKINDS + 1];
        let point = pr.op == (SIFT_COL_CMP_EQ as i32) || pr.op == (SIFT_COL_CMP_IN as i32);
        let store = sift_f2d_col_def_store(&*ptr::from_ref(def).cast());
        if store == (SIFT_COLS_INT as i32) {
            if pr.op < (SIFT_COL_CMP_EQ as i32) || pr.op > (SIFT_COL_CMP_NOTIN as i32) {
                return Ok(None);
            }
            qr.is_int = true;
            qr.op = pr.op as u32;
            if qr.op < SIFT_COL_CMP_IN {
                let Some(value) = sift_pg_base::guard::opt_slice(pr.vals, pr.nvals.max(0) as usize).first() else {
                    return Ok(None);
                };
                qr.scalar = value.v_bits as i64;
            }
            qr.ent[SkipKind::IntBitset64 as usize] = find_entry(rr, pr.col, SkipKind::IntBitset64);
            qr.ent[SkipKind::ExactSet as usize] = find_entry(rr, pr.col, SkipKind::ExactSet);
            if (pr.op == (SIFT_COL_CMP_IN as i32) || pr.op == (SIFT_COL_CMP_NOTIN as i32))
                && (qr.ent[SkipKind::IntBitset64 as usize] >= 0 || qr.ent[SkipKind::ExactSet as usize] >= 0)
            {
                let Some(values) = sift_f2d_pred_i64_set_try(ps, pr)? else {
                    return Ok(None);
                };
                qr.ivals = values.as_ptr();
                qr.nivals = values.len() as u32;
            }
            if point && (pr.nvals as usize) <= SKIP_BLOOM_MAX_PROBES {
                qr.ent[SkipKind::BloomSb as usize] = find_entry(rr, pr.col, SkipKind::BloomSb);
                if qr.ent[SkipKind::BloomSb as usize] >= 0 {
                    let nv = pr.nvals.max(0) as usize;
                    let hashes = alloc_typed::<u64>(nv.max(1), false)?;
                    let vals = sift_pg_base::guard::opt_slice(pr.vals, nv);
                    for (slot, v) in crate::f2::storage::common::raw_slice_mut(hashes, nv).iter_mut().zip(vals) {
                        *slot = skip_hash_i64(v.v_bits as i64);
                    }
                    qr.hashes = hashes;
                    qr.nhashes = nv as u32;
                }
            }
        } else if store == (SIFT_COLS_STR as i32) {
            let undecided = (crate::host::bindings().agg.sift_f2_undecided)(def, ptr::from_ref(pr).cast());
            if let Some(dict) = dict
                && (pr.op <= (SIFT_COL_CMP_NOTIN as i32)
                    || pr.op == (SIFT_COL_CMP_IPREFIX as i32)
                    || pr.op == (SIFT_COL_CMP_IEQ as i32)
                    || pr.op == (SIFT_COL_CMP_IIN as i32)
                    || (colop_scans(pr.op) && !colop_is_ext(pr.op))
                    || pr.op == (SIFT_COL_CMP_PREFIX as i32))
                && !undecided
            {
                qr.ent[SkipKind::DictBitset as usize] = find_entry(rr, pr.col, SkipKind::DictBitset);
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
                let hashes = alloc_typed::<u64>(nv.max(1), false)?;
                let vals = sift_pg_base::guard::opt_slice(pr.vals, nv);
                for (slot, v) in crate::f2::storage::common::raw_slice_mut(hashes, nv).iter_mut().zip(vals) {
                    let sptr = core::ptr::with_exposed_provenance::<u8>(v.v_bits as usize);
                    let sbytes = sift_pg_base::guard::some_slice(sptr, v.len as usize).unwrap_or(&[]);
                    *slot = skip_hash_bytes(sbytes);
                }
                qr.hashes = hashes;
                qr.nhashes = nv as u32;
            }
            let tri_ok = if pr.op == (SIFT_COL_CMP_ICONTAINS as i32) {
                pr.nvals == 1 && !(crate::host::bindings().agg.sift_f2_collation_undecided)(ptr::from_ref(pr).cast())
            } else {
                matches!(
                    pr.op as u32,
                    SIFT_COL_CMP_EQ | SIFT_COL_CMP_PREFIX | SIFT_COL_CMP_CONTAINS | SIFT_COL_CMP_SUFFIX
                ) && !undecided
            };
            if tri_ok {
                qr.ent[SkipKind::TrigramSb as usize] = find_entry(rr, pr.col, SkipKind::TrigramSb);
            }
            if qr.ent[SkipKind::TrigramSb as usize] >= 0 && pr.nvals > 0 && !pr.vals.is_null() {
                let v0 = &*pr.vals;
                let sptr = core::ptr::with_exposed_provenance::<u8>(v0.v_bits as usize);
                let sbytes = if v0.len == 0 || sptr.is_null() {
                    &[]
                } else {
                    sift_pg_base::guard::opt_slice(sptr, v0.len as usize)
                };
                qr.ntri = windows(sbytes, pr.op == (SIFT_COL_CMP_ICONTAINS as i32), &mut qr.tri);
                if qr.ntri == 0 {
                    qr.ent[SkipKind::TrigramSb as usize] = -1;
                }
            }
        }
        if qr.nhashes > 1 {
            let hs = sift_pg_base::guard::opt_slice_mut(qr.hashes, qr.nhashes as usize);
            hs.sort_unstable();
        }
        if qr.ent[1..=SKIP_NKINDS].iter().any(|&e| e >= 0) {
            return Ok(Some(query));
        }
        Ok(None)
    }
}

pub fn sift_rs_skip_probe_kind(
    reader: sift_pg_col::host::types::PartReader<'_>,
    rr: &mut CSkipReader,
    qr: &CSkipQuery,
    g: u32,
    no_nulls: bool,
    kind_out: &mut c_int,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        *kind_out = 0;
        let rel = reader.rel;
        let (mut out, ng) = (SIFT_SKIP_MAY_MATCH, rr.h.ngranules);
        let nent = rr.h.nentries as usize;
        let descs = sift_pg_base::guard::some_slice(rr.desc, nent).unwrap_or(&[]);
        let metas = crate::f2::storage::common::raw_slice_mut(rr.meta, nent);
        for k in 1..=SKIP_NKINDS {
            let e = qr.ent[k];
            if e < 0 {
                continue;
            }
            let eu = e as usize;
            let (d, m) = (descs[eu], &mut metas[eu]);
            if m.off.is_null() {
                let bytes = ((ng as usize) + 1) * 4 + (ng as usize);
                let mem = alloc_typed_in::<u8>(context_ptr(rr.cx.as_ref()), bytes, false)?;
                let mem_sl = crate::f2::storage::common::raw_slice_mut(mem, bytes);
                crate::f2::storage::part::base::api::sift_r3_part_read_section_bytes(
                    rel,
                    reader.part,
                    &rr.sec,
                    u64::from(d.meta_off),
                    mem_sl,
                )?;
                m.off = mem.cast::<u32>();
                m.flags = mem_sl[((ng as usize) + 1) * 4..].as_mut_ptr();
            }
            let m_flags = sift_pg_base::guard::some_slice(m.flags, ng as usize).unwrap_or(&[]);
            let fl = m_flags[g as usize];
            if fl == SKIP_GRAN_EMPTY {
                *kind_out = c_int::from(d.kind);
                return Ok(SIFT_SKIP_PRUNE);
            }
            if fl != SKIP_GRAN_PRESENT {
                continue;
            }
            let m_off = sift_pg_base::guard::some_slice(m.off, ng as usize + 1).unwrap_or(&[]);
            let (g_from, g_to) = (m_off[g as usize], m_off[(g + 1) as usize]);
            let data_off = u64::from(d.data_off);
            let from = data_off + u64::from(g_from);
            let to = data_off + u64::from(g_to);
            let len = to.saturating_sub(from);
            if to <= from || to > rr.sec.len || (len as usize) > PG_MAX_ALLOC_SIZE {
                return Err(corrupt_err("A payload of the skipping indexes of the part lies outside it."));
            }
            let pay = if (len as usize) > SKIP_SPAN_BYTES {
                if len > rr.buf_cap {
                    rr.buf = if rr.buf.is_null() {
                        alloc_typed_in::<u8>(context_ptr(rr.cx.as_ref()), len as usize, false)?
                    } else {
                        sift_host_realloc(rr.buf.cast(), ptr::null_mut(), len as usize, ptr::null_mut()).cast::<u8>()
                    };
                    rr.buf_cap = len;
                }
                let buf_sl = crate::f2::storage::common::raw_slice_mut(rr.buf, len as usize);
                crate::f2::storage::part::base::api::sift_r3_part_read_section_bytes(
                    rel,
                    reader.part,
                    &rr.sec,
                    from,
                    buf_sl,
                )?;
                &*buf_sl
            } else {
                let sp = &mut rr.span[eu % SKIP_SPAN_SLOTS];
                if sp.bytes.is_null() {
                    sp.bytes = alloc_typed_in::<u8>(context_ptr(rr.cx.as_ref()), SKIP_SPAN_BYTES, false)?;
                }
                if from < sp.from || to > sp.to {
                    let mut end = to;
                    let lim = (g + 4).min(ng);
                    for j in (g + 2)..=lim {
                        let next = data_off + u64::from(m_off[j as usize]);
                        if next < end || (next - from) > (SKIP_SPAN_BYTES as u64) || next > rr.sec.len {
                            break;
                        }
                        end = next;
                    }
                    crate::f2::storage::part::base::api::sift_r3_part_read_section_bytes(
                        rel,
                        reader.part,
                        &rr.sec,
                        from,
                        crate::f2::storage::common::raw_slice_mut(sp.bytes, (end - from) as usize),
                    )?;
                    sp.from = from;
                    sp.to = end;
                }
                let sp_sl = sift_pg_base::guard::some_slice(sp.bytes, SKIP_SPAN_BYTES).unwrap_or(&[]);
                &sp_sl[(from - sp.from) as usize..][..len as usize]
            };
            let v = judge(qr, &d, pay, no_nulls);
            if v == SIFT_SKIP_PRUNE {
                *kind_out = c_int::from(d.kind);
                return Ok(v);
            }
            if v == SIFT_SKIP_ALL_MATCH {
                out = v;
            }
        }
        Ok(out)
    }
}
