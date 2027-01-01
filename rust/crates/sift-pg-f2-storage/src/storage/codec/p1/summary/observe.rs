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
            for c in 0..rows.layout().ncols() {
                let (cs, column) = (&mut *sum.cols.add(c), rows.column(c));
                let (nv, isnull_opt, tag_opt) = (column.len() as u32, Some(column.nulls()), Some(column.tags()));
                let is_key_leaf = !f.key_leaf.is_null() && *f.key_leaf.add(c);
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
                    let mut ddata = cs.dict_bytes.data;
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
                            let hit_mru = last_id >= 0
                                && last_len == len
                                && (len == 0
                                    || raw_slice(ddata.add(last_off as usize).cast::<u8>(), len as usize) == s_sl);
                            if hit_mru {
                                *cs.dict_freq.add(last_id as usize) += 1;
                            } else {
                                let slot = if use_fast { fast_str_slot(s_sl) } else { 0 };
                                let fid = if use_fast { fast[slot] } else { -1 };
                                let hit_fast = fid >= 0 && {
                                    let flen = *cs.dict_len.add(fid as usize);
                                    flen == len
                                        && (len == 0
                                            || raw_slice(
                                                ddata.add(*cs.dict_off.add(fid as usize) as usize).cast::<u8>(),
                                                len as usize,
                                            ) == s_sl)
                                };
                                if hit_fast {
                                    *cs.dict_freq.add(fid as usize) += 1;
                                    last_id = fid;
                                    last_len = len;
                                    last_off = *cs.dict_off.add(fid as usize);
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
                                        ddata = cs.dict_bytes.data;
                                        last_id = id;
                                        last_len = len;
                                        last_off = *cs.dict_off.add(id as usize);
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
pub(crate) fn sift_r3_p1_summary_serialize(sum: &CP1WorkerSummary) -> Result<(*mut u8, usize), SiftError> {
    let mut buf = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
    sb_init(&mut buf)?;
    let res: Result<(), SiftError> = (|| {
        sb_append(&mut buf, &P1_SUM_MAGIC.to_ne_bytes())?;
        sb_append(&mut buf, &(sum.ncols as u32).to_ne_bytes())?;
        sb_append(&mut buf, &sum.total_rows.to_ne_bytes())?;
        for cs in unsafe { opt_slice(sum.cols, sum.ncols.max(0) as usize) } {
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
            sb_append(&mut buf, &flags)?;
            sb_append(&mut buf, &cs.int_min.to_ne_bytes())?;
            sb_append(&mut buf, &cs.int_max.to_ne_bytes())?;
            if !cs.int_overflow && cs.int_ndist > 0 {
                sb_append_raw(&mut buf, cs.int_seen.as_ptr().cast::<u8>(), (cs.int_ndist as usize) * 8)?;
            }
            sb_append(&mut buf, &cs.non_null_count.to_ne_bytes())?;
            sb_append(&mut buf, &cs.total_str_bytes.to_ne_bytes())?;
            sb_append_raw(&mut buf, cs.distinct_est_hll.as_ptr().cast::<u8>(), 64 * 8)?;
            let dn = if cs.dict_overflow { 0 } else { cs.dict_n };
            let dbytes = if cs.dict_overflow { 0 } else { cs.dict_bytes.len as u32 };
            sb_append(&mut buf, &dn.to_ne_bytes())?;
            sb_append(&mut buf, &dbytes.to_ne_bytes())?;
            if !cs.dict_overflow && cs.dict_n > 0 {
                sb_append_raw(&mut buf, cs.dict_off.cast::<u8>(), (cs.dict_n as usize) * 4)?;
                sb_append_raw(&mut buf, cs.dict_len.cast::<u8>(), (cs.dict_n as usize) * 4)?;
                sb_append_raw(&mut buf, cs.dict_freq.cast::<u8>(), (cs.dict_n as usize) * 8)?;
                if cs.dict_bytes.len > 0 {
                    sb_append_raw(&mut buf, cs.dict_bytes.data.cast::<u8>(), cs.dict_bytes.len as usize)?;
                }
            }
            sb_append(&mut buf, &cs.nsamples.to_ne_bytes())?;
            if cs.kind == (SIFT_CELL_STR as u8) && cs.nsamples > 0 {
                for (i, &sl) in unsafe { opt_slice(cs.str_samp_len, cs.nsamples as usize) }.iter().enumerate() {
                    let tg = unsafe { *cs.str_samp_tag.add(i) };
                    sb_append(&mut buf, &sl.to_ne_bytes())?;
                    sb_append(&mut buf, &[tg])?;
                    if sl > 0 {
                        let sp = unsafe { *cs.str_samp.add(i) };
                        sb_append_raw(&mut buf, sp.cast::<u8>(), sl as usize)?;
                    }
                }
            } else if cs.kind == (SIFT_CELL_F8 as u8) && cs.nsamples > 0 {
                sb_append_raw(&mut buf, cs.f8_samp.cast::<u8>(), (cs.nsamples as usize) * 8)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = res {
        unsafe { scope_free(buf.data) };
        return Err(e);
    }
    Ok((buf.data.cast(), buf.len as usize))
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
/// Frees the summary, if there is one.
///
/// # Safety
/// `sum` must be null or live, and not be used again.
pub(crate) unsafe fn sift_p1_summary_free(sum: *mut CP1WorkerSummary) {
    unsafe {
        if sum.is_null() {
            return;
        }
        let sum = &mut *sum;
        let held = sum.preagg.as_ref().map_or(0, Rows::mem_bytes);
        let freed = sift_r3_p1_ctx_mem_allocated(&*sum.cx) + held;
        pg_mcxt_delete(sum.cx);
        (crate::host::bindings().crt.sift_mem_release_os)(freed);
    }
}
