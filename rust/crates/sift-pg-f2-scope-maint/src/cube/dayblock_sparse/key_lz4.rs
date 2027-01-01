use super::*;
pub(crate) unsafe fn sparse_merge_day_mask_inner(
    c: &mut WireCursor<'_>,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    meas_mask: SiftMeasMaskC,
    dst: &mut SiftScopeDayTableC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut cube = crate::cube::cube::CubeGuard::default();
        if !sparse_read_day_mask_inner(c, sh, vf, day_id, meas_mask, Some(&mut cube.0))? {
            return Ok(false);
        }
        if dst.cap != 0 && !sift_scope_shape_compatible(&dst.shape, &cube.0.shape) {
            c.bad = true;
            return Ok(false);
        }
        sday_merge_cube_mask_inner(dst, cube.0.shape, day_id, &cube.0, meas_mask)?;
        Ok(true)
    }
}
pub fn sift_rs_f2a_dayblock_pack_key(
    key_ord: u32,
    dtr: &SiftScopeDayTableC,
    out: &mut Vec<u8>,
    entry: &mut SiftScopeDayBlockEntryC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
    if force_dense || dtr.n == 0 {
        *ok_out = false;
        return Ok(());
    }
    let entries = dtr.entries();
    let (first_day, last_day) = (entries[0].day_id, entries[entries.len() - 1].day_id);
    let first_mid = scope_month_of(sift_scope_day_start(first_day));
    let last_mid = scope_month_of(sift_scope_day_start(last_day));
    let span = i64::from(last_mid) - i64::from(first_mid);
    if span < 0 || span > i64::from(u32::MAX) {
        *ok_out = false;
        return Ok(());
    }
    let nmonths = entries
        .chunk_by(|a, b| {
            scope_month_of(sift_scope_day_start(a.day_id)) == scope_month_of(sift_scope_day_start(b.day_id))
        })
        .count() as u32;
    if nmonths <= 1 {
        *ok_out = false;
        return Ok(());
    }
    let vf = sparse_analyze_inner(dtr, 0, dtr.n);
    let mut raw = Vec::new();
    sparse_write_header_vec(&mut raw, &dtr.shape, vf);
    put_var(&mut raw, u64::from(nmonths));
    let (mut prev_mid, mut i) = (first_mid, 0u32);
    for run in entries.chunk_by(|a, b| {
        scope_month_of(sift_scope_day_start(a.day_id)) == scope_month_of(sift_scope_day_start(b.day_id))
    }) {
        let mid = scope_month_of(sift_scope_day_start(run[0].day_id));
        let mstart = sift_scope_day_of(sift_scope_month_start(mid));
        let mut mask = 0u32;
        for entry in run {
            let d = entry.day_id - mstart;
            if !(0..31).contains(&d) {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "dayblock: day outside month"));
            }
            mask |= 1u32 << (d as u32);
        }
        if i > 0 {
            put_var(&mut raw, (i64::from(mid) - i64::from(prev_mid) - 1) as u64);
        }
        put_var(&mut raw, u64::from(mask));
        let j = i + (run.len() as u32);
        for kk in i..j {
            sparse_write_day_vec(&mut raw, dtr, kk, vf)?;
        }
        if raw.len() > SIFT_DAYBLOCK_KEY_PACK_MAX_RAW {
            *ok_out = false;
            return Ok(());
        }
        prev_mid = mid;
        i = j;
    }
    let packed = if raw.len() >= 128 && scope_inner_lz4() { lz4_try_compress(&raw) } else { None };
    let (stored_bytes, is_lz4) = match &packed {
        Some(p) => (p.as_slice(), true),
        None => (raw.as_slice(), false),
    };
    *entry = SiftScopeDayBlockEntryC {
        key_ord,
        month_id: first_mid,
        day_mask: span as u32,
        len: stored_bytes.len() as u32,
        off: 0,
        raw_len: raw.len() as u32,
        flags: SIFT_DAYBLOCK_KEY_PACK | if is_lz4 { SIFT_DAYBLOCK_LZ4 } else { 0 },
        pad: [0; 3],
    };
    out.extend_from_slice(stored_bytes);
    *ok_out = true;
    Ok(())
}
fn sparse_read_key_month_hdr(c: &mut WireCursor<'_>, mi: u64, cur_mid: &mut i64, mask64: &mut u64) -> bool {
    if mi > 0 {
        let dm = c.get_var();
        if c.bad || dm > i32::MAX as u64 || *cur_mid + 1 + (dm as i64) > i64::from(i32::MAX) {
            c.bad = true;
            return false;
        }
        *cur_mid += 1 + (dm as i64);
    }
    *mask64 = c.get_var();
    if c.bad || *mask64 == 0 || (*mask64 >> 31) != 0 {
        c.bad = true;
        return false;
    }
    true
}
fn sparse_key_open(
    c: &mut WireCursor<'_>,
    entry: &SiftScopeDayBlockEntryC,
    sh: &mut SiftScopeShapeC,
    vf: &mut u8,
    nmonths: &mut u64,
    cur_mid: &mut i64,
) -> bool {
    if !sparse_read_header_inner(c, sh, vf) {
        return false;
    }
    *nmonths = c.get_var();
    if c.bad || *nmonths == 0 {
        c.bad = true;
        return false;
    }
    *cur_mid = i64::from(entry.month_id);
    true
}
pub(crate) unsafe fn sparse_key_walk_inner(
    c: &mut WireCursor<'_>,
    entry: &SiftScopeDayBlockEntryC,
    target: &mut crate::cube::dayblock::unpack::DayDestination<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut sh = SiftScopeShapeC::default();
        let (mut vf, mut nmonths, mut cur_mid) = (0u8, 0u64, 0i64);
        if sparse_key_open(c, entry, &mut sh, &mut vf, &mut nmonths, &mut cur_mid) {
            for mi in 0..nmonths {
                if c.bad {
                    break;
                }
                let mut mask64 = 0u64;
                if !sparse_read_key_month_hdr(c, mi, &mut cur_mid, &mut mask64) {
                    break;
                }
                let mstart = sift_scope_day_of(sift_scope_month_start(cur_mid as i32));
                for d in 0..31u32 {
                    if c.bad {
                        break;
                    }
                    if ((mask64 >> d) & 1) == 0 {
                        continue;
                    }
                    let day_id = mstart + (d as i32);
                    if !target.read_sparse(c, &sh, vf, day_id)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(!c.bad && c.is_empty())
    }
}
pub(crate) fn lz4_wrap_write_alg_vec(raw: &[u8], alg_base: u8, out: &mut Vec<u8>) {
    let packed = if raw.len() >= 128 && scope_inner_lz4() { lz4_try_compress(raw) } else { None };
    if let Some(p) = packed {
        let rlen = raw.len() as u32;
        put_u8(out, alg_base + 1);
        out.extend_from_slice(&rlen.to_ne_bytes());
        out.extend_from_slice(&p);
    } else {
        put_u8(out, alg_base);
        out.extend_from_slice(raw);
    }
}
pub(crate) fn read_day_block(
    bytes: &[u8],
    allow_sparse: bool,
) -> Result<Option<(std::borrow::Cow<'_, [u8]>, bool)>, sift_host::SiftError> {
    let Some((&alg, payload)) = bytes.split_first() else { return Ok(None) };
    if alg > 3 || (alg >= 2 && !allow_sparse) {
        return Ok(None);
    }
    let sparse = alg >= 2;
    if alg & 1 == 0 {
        return Ok(Some((std::borrow::Cow::Borrowed(payload), sparse)));
    }
    let Some((size, src)) = payload.split_first_chunk::<4>() else { return Ok(None) };
    require_lz4()?;
    let n = u32::from_ne_bytes(*size) as usize;
    if n == 0 || n / 255 > src.len() || n > PG_MAX_ALLOC_SIZE {
        return Ok(None);
    }
    let mut dst = vec![0; n];
    Ok(lz4_decompress_exact(src, &mut dst).then_some((std::borrow::Cow::Owned(dst), sparse)))
}
