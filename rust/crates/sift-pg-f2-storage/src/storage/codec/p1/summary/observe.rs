use super::*;
use sift_pg_base::hash::hash_bytes;
/// Notes what the values of `rows` look like, for the choice of the codecs.
pub(crate) fn sift_r3_p1_summary_observe(sum: &mut CP1WorkerSummary, rows: &Rows) -> Result<(), SiftError> {
    unsafe {
        if rows.is_empty() {
            return Ok(());
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sum.cx);
        let res: Result<(), SiftError> = (|| {
            sum.total_rows += rows.len() as u64;
            let f = &*sum.f;
            let ncols = rows.layout().ncols();
            let key_leaves = opt_slice(f.key_leaf, ncols);
            for (c, cs) in raw_slice_mut(sum.cols, ncols).iter_mut().enumerate() {
                let column = rows.column(c);
                let (nv, isnull_opt, tag_opt) = (column.len() as u32, Some(column.nulls()), Some(column.tags()));
                let is_key_leaf = key_leaves.get(c).copied().unwrap_or(false);
                if !cs.has_exc && tag_opt.is_some_and(tags_have_exc) {
                    cs.has_exc = true;
                }
                if is_key_leaf {
                    scan_key_presence(
                        isnull_opt,
                        tag_opt,
                        nv as usize,
                        &mut cs.any_key_present,
                        &mut cs.any_key_absent,
                    );
                }
                let spans = match column.values() {
                    Values::Text(spans) => &spans[..],
                    _ => &[][..],
                };
                if let Values::Int(iv) = column.values() {
                    let mut non_null = cs.non_null_count;
                    let mut has_range = cs.has_int_range;
                    let mut imin = cs.int_min;
                    let mut imax = cs.int_max;
                    let mut hll = cs.distinct_est_hll;
                    observe_int_col(
                        iv,
                        isnull_opt,
                        nv as usize,
                        &mut non_null,
                        &mut has_range,
                        &mut imin,
                        &mut imax,
                        &mut hll,
                        |v| {
                            if !cs.int_overflow && cs.group1 == 0 {
                                p1_int_seen_add(cs, v);
                            }
                        },
                    );
                    cs.non_null_count = non_null;
                    cs.has_int_range = has_range;
                    cs.int_min = imin;
                    cs.int_max = imax;
                    cs.distinct_est_hll = hll;
                } else if let Values::Float(fv) = column.values() {
                    let samp = raw_slice_mut(cs.f8_samp, cs.sample_cap as usize);
                    observe_f8_reservoir(
                        fv,
                        isnull_opt,
                        nv as usize,
                        samp,
                        &mut cs.nsamples,
                        cs.sample_cap,
                        &mut cs.seen,
                        &mut cs.non_null_count,
                        &mut sum.prng_state,
                    );
                } else {
                    let mut track_dict = !cs.dict_overflow && cs.hint == SIFT_CHINT_AUTO;
                    let samp_step = (nv / 64).max(1);
                    let mut next_samp = 0u32;
                    let mut samp_mask =
                        if cs.non_null_count > 65536 && cs.nsamples >= cs.sample_cap { 1023u32 } else { 15u32 };
                    let mut fast = [-1i32; P1_FAST_SLOTS];
                    let use_fast = track_dict && nv >= 32;
                    let mut last_id = -1i32;
                    let mut last_len = 0u32;
                    let mut last_off = 0u32;
                    for i in 0..nv {
                        let iu = i as usize;
                        if isnull_opt.is_some_and(|nu| nu[iu]) {
                            continue;
                        }
                        let s_sl = rows.bytes(spans[iu]);
                        let len = s_sl.len() as u32;
                        cs.non_null_count += 1;
                        cs.total_str_bytes += len as u64;
                        if track_dict {
                            let dbytes = opt_slice(cs.dict_bytes.data.cast::<u8>(), cs.dict_bytes.len.max(0) as usize);
                            let hit_mru = last_id >= 0
                                && last_len == len
                                && (len == 0 || &dbytes[last_off as usize..last_off as usize + len as usize] == s_sl);
                            if hit_mru {
                                raw_slice_mut(cs.dict_freq, cs.dict_n as usize)[last_id as usize] += 1;
                            } else {
                                let slot = if use_fast { fast_str_slot(s_sl) } else { 0 };
                                let fid = if use_fast { fast[slot] } else { -1 };
                                let dn = cs.dict_n as usize;
                                let d_offs = opt_slice(cs.dict_off, dn);
                                let hit_fast = fid >= 0 && {
                                    let fidu = fid as usize;
                                    opt_slice(cs.dict_len, dn)[fidu] == len
                                        && (len == 0
                                            || &dbytes[d_offs[fidu] as usize..d_offs[fidu] as usize + len as usize]
                                                == s_sl)
                                };
                                if hit_fast {
                                    let fidu = fid as usize;
                                    raw_slice_mut(cs.dict_freq, dn)[fidu] += 1;
                                    (last_id, last_len, last_off) = (fid, len, d_offs[fidu]);
                                } else {
                                    let h = hash_bytes(s_sl);
                                    let mut is_new = false;
                                    let id = dict_set_insert_id(cs, s_sl, h, 1, Some(&mut is_new))?;
                                    if is_new || cs.dict_overflow {
                                        hll_add_str(&mut cs.distinct_est_hll, s_sl);
                                    }
                                    if cs.dict_overflow {
                                        track_dict = false;
                                        next_samp = i.saturating_add(samp_step);
                                    } else {
                                        (last_id, last_len, last_off) =
                                            (id, len, opt_slice(cs.dict_off, cs.dict_n as usize)[id as usize]);
                                        if use_fast {
                                            fast[slot] = id;
                                        }
                                    }
                                }
                            }
                        } else {
                            hll_add_str(&mut cs.distinct_est_hll, s_sl);
                        }
                        let take_sample = track_dict && (i & samp_mask) == 0
                            || !track_dict && i >= next_samp && {
                                next_samp = i.saturating_add(samp_step);
                                true
                            };
                        if cs.sample_cap > 0 && take_sample {
                            let tg = tag_opt.map_or(0, |t| t[iu]);
                            observe_str_sample(&mut sum.prng_state, cs, s_sl, tg)?;
                            if cs.non_null_count > 65536 && cs.nsamples >= cs.sample_cap {
                                samp_mask = 1023;
                            }
                        }
                    }
                }
            }
            if let Some(sample) = sum.preagg.as_mut() {
                let (most_rows, most_bytes) = (sum.preagg_cap as usize, sum.preagg_mem_cap);
                for row in (0..rows.len()).step_by((rows.len() / 64).max(1)) {
                    if sample.len() >= most_rows || sample.mem_bytes() >= most_bytes {
                        break;
                    }
                    sample.copy_row(rows, row, FROZEN_TRANSACTION_ID, 0)?;
                }
            }
            Ok(())
        })();
        drop(_mcxt);
        res
    }
}
/// The bytes of the summary for another worker, allocated in the current memory context.
pub(crate) fn sift_r3_p1_summary_serialize(sum: &CP1WorkerSummary) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&P1_SUM_MAGIC.to_ne_bytes());
    buf.extend_from_slice(&(sum.ncols as u32).to_ne_bytes());
    buf.extend_from_slice(&sum.total_rows.to_ne_bytes());
    // SAFETY: `sum.cols` holds `sum.ncols` initialized column summaries and each summary owns its dict/sample buffers.
    unsafe {
        for cs in opt_slice(sum.cols, sum.ncols.max(0) as usize) {
            let flags = [
                cs.kind,
                u8::from(cs.dict_overflow),
                u8::from(cs.has_exc),
                u8::from(cs.any_key_present),
                u8::from(cs.any_key_absent),
                u8::from(cs.has_int_range),
                u8::from(cs.int_overflow),
                if cs.int_overflow { 0 } else { cs.int_ndist },
            ];
            buf.extend_from_slice(&flags);
            buf.extend_from_slice(&cs.int_min.to_ne_bytes());
            buf.extend_from_slice(&cs.int_max.to_ne_bytes());
            if !cs.int_overflow && cs.int_ndist > 0 {
                for &v in &cs.int_seen[..cs.int_ndist as usize] {
                    buf.extend_from_slice(&v.to_ne_bytes());
                }
            }
            buf.extend_from_slice(&cs.non_null_count.to_ne_bytes());
            buf.extend_from_slice(&cs.total_str_bytes.to_ne_bytes());
            for &w in &cs.distinct_est_hll {
                buf.extend_from_slice(&w.to_ne_bytes());
            }
            let dn = if cs.dict_overflow { 0 } else { cs.dict_n };
            let dbytes = if cs.dict_overflow { 0 } else { cs.dict_bytes.len as u32 };
            buf.extend_from_slice(&dn.to_ne_bytes());
            buf.extend_from_slice(&dbytes.to_ne_bytes());
            if !cs.dict_overflow && cs.dict_n > 0 {
                buf.extend_from_slice(opt_slice(cs.dict_off.cast::<u8>(), (cs.dict_n as usize) * 4));
                buf.extend_from_slice(opt_slice(cs.dict_len.cast::<u8>(), (cs.dict_n as usize) * 4));
                buf.extend_from_slice(opt_slice(cs.dict_freq.cast::<u8>(), (cs.dict_n as usize) * 8));
                if cs.dict_bytes.len > 0 {
                    buf.extend_from_slice(opt_slice(cs.dict_bytes.data.cast::<u8>(), cs.dict_bytes.len as usize));
                }
            }
            buf.extend_from_slice(&cs.nsamples.to_ne_bytes());
            if cs.kind == (SIFT_CELL_STR as u8) && cs.nsamples > 0 {
                let ns = cs.nsamples as usize;
                let (tags, samps) = (opt_slice(cs.str_samp_tag, ns), opt_slice(cs.str_samp, ns));
                for (i, &sl) in opt_slice(cs.str_samp_len, ns).iter().enumerate() {
                    buf.extend_from_slice(&sl.to_ne_bytes());
                    buf.extend_from_slice(&[tags[i]]);
                    if sl > 0 {
                        buf.extend_from_slice(opt_slice(samps[i].cast::<u8>(), sl as usize));
                    }
                }
            } else if cs.kind == (SIFT_CELL_F8 as u8) && cs.nsamples > 0 {
                buf.extend_from_slice(opt_slice(cs.f8_samp.cast::<u8>(), (cs.nsamples as usize) * 8));
            }
        }
    }
    buf
}
pub(crate) fn rd_bytes(cur: &mut &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    if cur.len() < dst.len() {
        return Err(invalid_err("sift: p1 summary truncated"));
    }
    let (head, rest) = cur.split_at(dst.len());
    dst.copy_from_slice(head);
    *cur = rest;
    Ok(())
}
pub(crate) fn rd_u32(cur: &mut &[u8]) -> Result<u32, SiftError> {
    let mut b = [0u8; 4];
    rd_bytes(cur, &mut b)?;
    Ok(u32::from_ne_bytes(b))
}
pub(crate) fn rd_u64(cur: &mut &[u8]) -> Result<u64, SiftError> {
    let mut b = [0u8; 8];
    rd_bytes(cur, &mut b)?;
    Ok(u64::from_ne_bytes(b))
}
pub(super) fn release_summary(sum: &CP1WorkerSummary) {
    unsafe {
        let held = sum.preagg.as_ref().map_or(0, Rows::mem_bytes);
        let freed = sift_r3_p1_ctx_mem_allocated(&*sum.cx) + held;
        pg_mcxt_delete(sum.cx);
        (crate::host::bindings().crt.sift_mem_release_os)(freed);
    }
}
