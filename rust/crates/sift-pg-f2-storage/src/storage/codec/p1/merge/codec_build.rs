use super::*;
use crate::storage::granule::ScopeSlice;
use sift_pg_base::colz;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
pub(super) fn build_str_codec(
    sc: &mut CBuildSharedCodecs,
    m: &MergeColState,
    c: usize,
    tier: c_int,
    compress_alg: c_int,
    framed: bool,
) -> Result<(), SiftError> {
    unsafe {
        let pc = &mut *sc.codecs;
        let nc = pc.ncols.max(0) as usize;
        let (fsst_sl, cdict_sl, raw_sl, rawlen_sl) = (
            opt_slice_mut(pc.fsst, nc),
            opt_slice_mut(pc.cdict, nc),
            opt_slice_mut(pc.raw, nc),
            opt_slice_mut(pc.rawlen, nc),
        );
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
            let t = scope_alloc(SIFT_FSST_SIZE, false)?.leak().as_mut_ptr();
            let samples: Vec<_> = m
                .str_p
                .iter()
                .zip(&m.str_len)
                .map(|(&p, &n)| sift_pg_base::guard::opt_slice(p.cast(), n as usize))
                .collect();
            train_fsst(&mut *t.cast(), &samples);
            let mut tmp = [0u8; 1024];
            let mut coded = 0u64;
            for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
                coded += sift_fsst_encode(t.cast(), sp, sl, tmp.as_mut_ptr()) as u64;
            }
            let mut table = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
            sb_init(&mut table)?;
            let st = sift_pg_base::host_result!(sift_r3_fsst_put_table_try(&mut table, t.cast()));
            if let Err(error) = st {
                sb_free(&mut table);
                scope_free(t.cast());
                return Err(error);
            }
            fsst_est = (table.len as u64) + m.total_str_bytes * coded / sample_bytes;
            if coded * 100 <= sample_bytes * 82 && fsst_est < m.total_str_bytes * 88 / 100 {
                fsst_sl[c] = t.cast();
                raw_sl[c] = table.data.cast::<u8>();
                rawlen_sl[c] = table.len as u32;
            } else {
                sb_free(&mut table);
                scope_free(t.cast());
            }
        }
        if tier == SIFT_TIER_COLD_L2
            && !framed
            && compress_alg >= 0
            && compress_alg != i32::from(SIFT_CC_ALG_LZ4)
            && colz::available(SIFT_CC_ALG_ZSTD)
            && m.total_str_bytes >= 32768
        {
            let zlim = limit_of(c"zstd_dict_bytes", 16_384) as u64;
            let dict_cap = zlim.min((SIFT_ZSTD_DICT_MIN_BYTES as u64).max(m.total_str_bytes / 16)) as usize;
            let dict = scope_alloc(dict_cap.max(1), false)?.leak().as_mut_ptr().cast::<u8>();
            let mut sbuf = Vec::new();
            let mut sizes = Vec::with_capacity(m.str_p.len());
            for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
                sizes.push(sl as usize);
                if sl > 0 {
                    sbuf.extend_from_slice(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl as usize));
                }
            }
            let zlen =
                sift_r3_p1_zstd_train_dict(sift_pg_base::guard::opt_slice_mut(dict.cast(), dict_cap), &sbuf, &sizes);
            if zlen >= SIFT_ZSTD_DICT_MIN_BYTES {
                let (cb, cdict) = match sift_r3_p1_cdict_in(&*sc.cx, opt_slice(dict.cast(), zlen)) {
                    Ok(v) => v,
                    Err(e) => {
                        scope_free(dict.cast());
                        return Err(e);
                    }
                };
                if let Some(dictionary) = cdict.as_ref() {
                    let mut raw = Vec::new();
                    for (&sp, &sl) in m.str_p.iter().zip(m.str_len.iter()) {
                        if raw.len() >= 16384 {
                            break;
                        }
                        if sl > 0 {
                            raw.extend_from_slice(sift_pg_base::guard::opt_slice(sp.cast::<u8>(), sl as usize));
                        }
                    }
                    let bcap = colz::bound(SIFT_CC_ALG_ZSTD, sample_bytes as usize);
                    let mut bout = vec![0u8; bcap.max(1)];
                    let with_d = sift_r3_p1_zstd_compress_zdict(dictionary, &raw, &mut bout[..bcap]);
                    let plain = host_colz_compress(i32::from(SIFT_CC_ALG_ZSTD), SIFT_ZSTD_L2_LEVEL, &raw, &mut bout);
                    let est_d = (zlen as u64) + m.total_str_bytes * (with_d as u64) / (raw.len().max(1) as u64);
                    if with_d > 0
                        && plain > 0
                        && with_d * 100 <= plain * 92
                        && (fsst_est == u64::MAX || est_d * 100 < fsst_est * 90)
                    {
                        fsst_sl[c] = ptr::null_mut();
                        cdict_sl[c] = cdict;
                        raw_sl[c] = dict;
                        rawlen_sl[c] = zlen as u32;
                        pc.nentries += 1;
                        return Ok(());
                    }
                    sift_r3_p1_cdict_disown(cb, cdict);
                }
            }
            scope_free(dict.cast());
        }
        if !raw_sl[c].is_null() {
            pc.nentries += 1;
        }
        Ok(())
    }
}
pub(crate) fn sift_r3_p1_build_shared_codecs<'a>(
    f: &CF2Rel,
    tier: c_int,
    workers: impl IntoIterator<Item = WorkerSummary<'a>>,
) -> Result<crate::storage::codec::p1::CodecOwner<CBuildSharedCodecs>, SiftError> {
    unsafe {
        let old = sift_r3_mcxt_current();
        use crate::storage::abi::base::sift_f2d_mcxt_create;
        let tmp = sift_f2d_mcxt_create(Some(&*old), c"sift f2 p1 merge")?;
        let sc_cx = sift_f2d_mcxt_create(Some(&*old), c"sift f2 shared codecs")?.into_raw();
        let tmp = tmp.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(tmp.cast());
        let res: Result<crate::storage::codec::p1::CodecOwner<CBuildSharedCodecs>, SiftError> = (|| {
            let (nc, f_ncols) = ((f.ncols as usize).max(1), f.ncols.max(0) as usize);
            let (f_hints, f_kinds, f_parents, f_skip_decl) = (
                opt_slice(f.spec.hints, f_ncols),
                opt_slice(f.kinds, f_ncols),
                opt_slice(f.parent, f_ncols),
                opt_slice(f.spec.skip_decl, f_ncols),
            );
            let mut mc: Vec<MergeColState> = (0..nc)
                .map(|c| {
                    let mut acc: CP1ColSummary = FromZeros::new_zeroed();
                    acc.dict_max = SIFT_P1_GLOBAL_DICT_CAP as u32;
                    acc.dict_bytes_max = SIFT_P1_GLOBAL_BYTES_CAP as u32;
                    let (kind, hint, group1, astext) = if c < f_ncols {
                        let h = f_hints.get(c).copied().unwrap_or(SIFT_CHINT_AUTO);
                        let kind = f_kinds[c] as u8;
                        let group1 = f_parents.get(c).copied().filter(|&p| p >= 0).map_or(0, |p| (p + 1) as u8);
                        (kind, h & !SIFT_CHINT_ASTEXT, group1, (h & SIFT_CHINT_ASTEXT) != 0)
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
            let mut sample: Option<&Rows> = None;
            for worker in workers {
                match worker {
                    WorkerSummary::Local(ls) => {
                        total_rows += ls.total_rows;
                        merge_from_local(&*tmp.cast(), &mut mc, ls, SIFT_P1_STR_SAMPLES, SIFT_P1_F8_SAMPLES)?;
                        sample = sample.or_else(|| ls.preagg.as_ref().filter(|rows| !rows.is_empty()));
                    }
                    WorkerSummary::Serialized(blob) => {
                        merge_from_blob(
                            &*tmp.cast(),
                            &mut mc,
                            f.ncols as usize,
                            blob,
                            &mut total_rows,
                            SIFT_P1_STR_SAMPLES,
                            SIFT_P1_F8_SAMPLES,
                        )?;
                    }
                }
            }
            let _sc_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sc_cx.cast());
            let sc_ptr = scope_alloc(core::mem::size_of::<CBuildSharedCodecs>(), true)?
                .leak()
                .as_mut_ptr()
                .cast::<CBuildSharedCodecs>();
            let sc = &mut *sc_ptr;
            sc.cx = sc_cx.cast();
            sc.ncols = f.ncols;
            sc.dicts = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            sc.dict_hash = scope_alloc(nc * core::mem::size_of::<CDictLookup>(), true)?.leak().as_mut_ptr().cast();
            sc.promos = scope_alloc(nc * core::mem::size_of::<CColPromo>(), true)?.leak().as_mut_ptr().cast();
            sc.codecs = scope_alloc(core::mem::size_of::<CPartCodecs>(), true)?.leak().as_mut_ptr().cast();
            let codecs = &mut *sc.codecs;
            codecs.ncols = f.ncols;
            codecs.fsst = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            codecs.cdict = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            codecs.raw = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            codecs.rawlen = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            sc.int_card = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            sc.total_rows = total_rows;
            sc.non_null = ScopeSlice::zeroed(nc)?.leak().as_mut_ptr();
            sc.scope_cols = scope_alloc(nc * core::mem::size_of::<CP1ScopeCol>(), true)?.leak().as_mut_ptr().cast();
            let point_pct = limit_of(c"point_distinct_pct", 25) as u64;
            let (scope_cols_sl, int_card_sl, non_null_sl, dicts_sl, promos_sl, dict_hash_sl) = (
                opt_slice_mut(sc.scope_cols, f_ncols),
                opt_slice_mut(sc.int_card, f_ncols),
                opt_slice_mut(sc.non_null, f_ncols),
                opt_slice_mut(sc.dicts, f_ncols),
                opt_slice_mut(sc.promos, f_ncols),
                opt_slice_mut(sc.dict_hash, f_ncols),
            );
            for (c, m) in mc.iter().enumerate().take(f_ncols) {
                let scol = &mut scope_cols_sl[c];
                let ndv = sift_f2_l0::p1_observe::hll_estimate(&m.hll);
                if m.kind == (SIFT_CELL_INT as u8) && m.group1 == 0 {
                    let ic = if m.int_overflow {
                        ndv.max((SIFT_P1_INT_CARD_CAP + 1) as u64).min(255) as u8
                    } else {
                        m.int_ndist
                    };
                    int_card_sl[c] = ic;
                }
                non_null_sl[c] = m.non_null_count;
                scol.dict_overflow = m.dict_overflow || (m.kind == (SIFT_CELL_STR as u8) && m.hint != SIFT_CHINT_AUTO);
                scol.has_exc = m.has_exc;
                scol.any_key_present = m.any_key_present;
                scol.any_key_absent = m.any_key_absent;
                scol.has_int_range = m.has_int_range;
                scol.int_overflow = m.int_overflow;
                scol.int_ndist = m.int_ndist;
                scol.int_min = m.int_min;
                scol.int_max = m.int_max;
                if m.int_ndist > 0 {
                    scol.int_seen[..m.int_ndist as usize].copy_from_slice(&m.int_seen[..m.int_ndist as usize]);
                }
                if m.kind == (SIFT_CELL_STR as u8) && m.hint == SIFT_CHINT_AUTO {
                    if let Some(dict) = build_shared_dict(&*sc_cx, m, scol)? {
                        dicts_sl[c] = dict.into_raw();
                    }
                }
                let dptr = dicts_sl[c];
                let skip_promo = !dptr.is_null() && {
                    let nd = (&*dptr).n;
                    crate::f2::storage::part::skip_build::needs_dict_bitset(f_skip_decl.get(c), nd)
                        || (nd <= SIFT_PAG_DIST_BM_BITS as u32
                            && (crate::host::bindings().preagg.sift_preagg_decl_distinct)(
                                f.spec.preagg_decl.cast::<sift_pg_table::types::SiftPreaggDecl>().as_ref(),
                                c as i32,
                            ))
                };
                if m.kind == (SIFT_CELL_STR as u8) && m.astext && m.str_p.len() >= 64 && !skip_promo {
                    let col_in = CColIn {
                        kind: SIFT_CELL_STR as i32,
                        s: m.str_p.as_ptr(),
                        slen: m.str_len.as_ptr(),
                        tag: m.str_tag.as_ptr(),
                        hint: m.hint,
                        group1: m.group1 as u16,
                        astext: true,
                        ..FromZeros::new_zeroed()
                    };
                    if crate::storage::granule::promo::sift_promo_infer(
                        &col_in,
                        m.str_p.len() as i32,
                        ptr::null(),
                        ptr::from_mut(&mut promos_sl[c]).cast(),
                    ) {
                        promos_sl[c].col = c as u16;
                        dicts_sl[c] = ptr::null_mut();
                        sc.npromo += 1;
                    }
                }
                let dptr2 = dicts_sl[c];
                if !dptr2.is_null() {
                    build_dict_lookup(&*dptr2, &mut dict_hash_sl[c])?;
                }
                if m.kind == (SIFT_CELL_STR as u8)
                    && dptr2.is_null()
                    && promos_sl[c].kind == SIFT_PROMO_NONE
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
                    if m.non_null_count >= total_rows / 2 && ndv >= m.non_null_count * point_pct / 100 {
                        sc.point_dir_colmask |= 1u64 << c;
                    }
                    if ndv >= 65 {
                        sc.skip_colmask |= 1u64 << c;
                    }
                }
            }
            if let Some(sample) = sample.filter(|rows| rows.len() >= 64) {
                let srows = lend(sample, &f.spec)?;
                let gstart = [0i32, srows.nrows];
                let mut sdicts_owned: Vec<Option<(Box<CR3DictEnc>, Vec<u32>)>> = (0..nc).map(|_| None).collect();
                let mut sdicts_ptrs: Vec<*const CR3DictEnc> = vec![ptr::null(); nc];
                for (c, &dptr) in sift_pg_base::guard::opt_slice(sc.dicts, f.ncols.max(0) as usize).iter().enumerate() {
                    if let (Values::Text(spans), false) = (sample.column(c).values(), dptr.is_null()) {
                        let code_of = |(span, &is_null): (_, &bool)| {
                            if is_null { Ok(0) } else { shared_dict_code_impl(sc, c, sample.bytes(span)) }
                        };
                        let cells = spans.iter().copied().zip(sample.column(c).nulls());
                        let mut rcodes = cells.map(code_of).collect::<Result<Vec<u32>, SiftError>>()?;
                        let mut dc = Box::new(*dptr);
                        dc.row_codes = rcodes.as_mut_ptr();
                        dc.nrows = rcodes.len() as i32;
                        sdicts_ptrs[c] = &*dc;
                        sdicts_owned[c] = Some((dc, rcodes));
                    }
                }
                sc.has_preagg_plan = (crate::host::bindings().preagg.sift_preagg_v2_plan)(
                    core::ptr::from_ref(&*srows).cast(),
                    sdicts_ptrs.as_ptr().cast(),
                    gstart.as_ptr(),
                    1,
                    &mut sc.preagg_plan,
                );
            }
            build_dictsec(sc, f, tier)?;
            Ok(crate::storage::codec::p1::CodecOwner::new(sc, crate::storage::codec::p1::wire::release_shared))
        })();
        drop(_mcxt);
        sift_r3_p1_mem_delete_release(&*tmp);
        (crate::host::bindings().crt.sift_mem_trim_if_free)(1024 * 1024);
        if res.is_err() {
            sift_r3_p1_mem_delete_release(&*sc_cx);
        }
        res
    }
}
