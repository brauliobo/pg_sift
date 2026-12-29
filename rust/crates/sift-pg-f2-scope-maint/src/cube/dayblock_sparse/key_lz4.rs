use super::*;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sparse_merge_day_mask_inner(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    meas_mask: SiftMeasMaskC,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut cube: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let ok =
            sparse_read_day_mask_inner(c, sh, vf, day_id, true, meas_mask, &raw mut cube, err)?;
        if !ok {
            return Ok(false);
        }
        let dr = &*dst;
        let compat = dr.cap == 0 || sift_scope_shape_compatible(&dr.shape, &cube.shape);
        if !compat {
            sift_scube_free(&mut cube);
            c.bad = true;
            return Ok(false);
        }
        let st = crate::status_of(
            err,
            sday_merge_cube_mask_inner(dst, cube.shape, day_id, &cube, meas_mask),
        );
        sift_scube_free(&mut cube);
        st.into_result()?;
        Ok(true)
    }
}
pub(crate) unsafe fn sparse_merge_day_inner(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        sparse_merge_day_mask_inner(
            c,
            sh,
            vf,
            day_id,
            crate::f2::cube::extrema::mm_all(),
            dst,
            err,
        )
    }
}
pub unsafe fn sift_rs_f2a_dayblock_pack_key(
    key_ord: u32,
    dt: *const SiftScopeDayTableC,
    out_buf: *mut u8,
    entry: &mut SiftScopeDayBlockEntryC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
        if force_dense || dt.is_null() {
            *ok_out = false;
            return Ok(());
        }
        let dtr = &*dt;
        if dtr.n == 0 {
            *ok_out = false;
            return Ok(());
        }
        let (first_day, last_day) = ((*dtr.e).day_id, (*dtr.e.add((dtr.n - 1) as usize)).day_id);
        let first_mid = scope_month_of(sift_scope_day_start(first_day));
        let last_mid = scope_month_of(sift_scope_day_start(last_day));
        let span = i64::from(last_mid) - i64::from(first_mid);
        if span < 0 || span > i64::from(u32::MAX) {
            *ok_out = false;
            return Ok(());
        }
        let (mut nmonths, mut k) = (0u32, 0u32);
        while k < dtr.n {
            let mid = scope_month_of(sift_scope_day_start((*dtr.e.add(k as usize)).day_id));
            nmonths += 1;
            k += 1;
            while k < dtr.n {
                let km = scope_month_of(sift_scope_day_start((*dtr.e.add(k as usize)).day_id));
                if km != mid {
                    break;
                }
                k += 1;
            }
        }
        if nmonths <= 1 {
            *ok_out = false;
            return Ok(());
        }
        let vf = sparse_analyze_inner(dtr, 0, dtr.n);
        let mut raw = Vec::new();
        sparse_write_header_vec(&mut raw, &dtr.shape, vf);
        put_var(&mut raw, u64::from(nmonths));
        let (mut prev_mid, mut i) = (first_mid, 0u32);
        while i < dtr.n {
            let mid = scope_month_of(sift_scope_day_start((*dtr.e.add(i as usize)).day_id));
            let mstart = sift_scope_day_of(sift_scope_month_start(mid));
            let (mut j, mut mask) = (i, 0u32);
            while j < dtr.n {
                let dj = (*dtr.e.add(j as usize)).day_id;
                if scope_month_of(sift_scope_day_start(dj)) != mid {
                    break;
                }
                let d = dj - mstart;
                if !(0..31).contains(&d) {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        "dayblock: day outside month",
                    ));
                }
                mask |= 1u32 << (d as u32);
                j += 1;
            }
            if i > 0 {
                put_var(&mut raw, (i64::from(mid) - i64::from(prev_mid) - 1) as u64);
            }
            put_var(&mut raw, u64::from(mask));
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
        let packed = if raw.len() >= 128 && scope_inner_lz4() {
            lz4_try_compress(&raw)
        } else {
            None
        };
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
        crate::call_host_ptr(|err| si_append(out_buf.cast(), stored_bytes, err))?;
        *ok_out = true;
        Ok(())
    }
}
fn sparse_read_key_month_hdr(
    c: &mut WireCurC,
    mi: u64,
    cur_mid: &mut i64,
    mask64: &mut u64,
) -> bool {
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
    c: &mut WireCurC,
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
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (entry.flags & !SIFT_DAYBLOCK_KNOWN) != 0 || (entry.flags & SIFT_DAYBLOCK_KEY_PACK) == 0
        {
            return Ok(false);
        }
        let mut raw_vec = Vec::new();
        let Some(raw_slice) = dayblock_raw_inner(bytes, entry, &mut raw_vec, err)? else {
            return Ok(false);
        };
        let mut c = WireCurC::from_raw(raw_slice.as_ptr().cast::<c_char>(), raw_slice.len());
        let mut sh = SiftScopeShapeC::default();
        let (mut vf, mut nmonths, mut cur_mid) = (0u8, 0u64, 0i64);
        if sparse_key_open(&mut c, entry, &mut sh, &mut vf, &mut nmonths, &mut cur_mid) {
            for mi in 0..nmonths {
                if c.bad {
                    break;
                }
                let mut mask64 = 0u64;
                if !sparse_read_key_month_hdr(&mut c, mi, &mut cur_mid, &mut mask64) {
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
                    if !dst.is_null() {
                        if !sparse_merge_day_inner(&mut c, &sh, vf, day_id, dst, err)? {
                            break;
                        }
                    } else {
                        let want = day_id >= lo_day && day_id <= hi_day;
                        let at = if per_day && want {
                            (day_id - lo_day) as usize
                        } else {
                            0
                        };
                        if !crate::f2::cube::dayblock::unpack::sparse_read_and_put_day(
                            &mut c,
                            &sh,
                            vf,
                            day_id,
                            want,
                            out.add(at),
                            any.add(at),
                            err,
                        )? {
                            break;
                        }
                    }
                }
            }
        }
        Ok(!c.bad && c.p == c.end)
    }
}
pub unsafe fn sift_rs_f2a_dayblock_sparse_key_walk(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    lo_day: i32,
    hi_day: i32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match sparse_key_walk_inner(bytes, &*entry, lo_day, hi_day, out, any, per_day, dst, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub(crate) fn lz4_wrap_write_alg_vec(raw: &[u8], alg_base: u8, out: &mut Vec<u8>) {
    let packed = if raw.len() >= 128 && scope_inner_lz4() {
        lz4_try_compress(raw)
    } else {
        None
    };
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
pub(crate) unsafe fn lz4_wrap_read_ex_inner(
    bytes: *const c_char,
    len: u32,
    raw_out: &mut *mut c_char,
    raw_len: &mut u32,
    owned: &mut bool,
    is_sparse: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        *owned = false;
        sift_pg_base::guard::write_opt(is_sparse, false);
        if len < 1 {
            return Ok(false);
        }
        let alg = *bytes as u8;
        if alg == 0 || (!is_sparse.is_null() && alg == 2) {
            sift_pg_base::guard::write_opt(is_sparse, alg == 2);
            *raw_out = bytes.add(1).cast_mut();
            *raw_len = len - 1;
            return Ok(true);
        }
        if (alg != 1 && (is_sparse.is_null() || alg != 3)) || len < 5 {
            return Ok(false);
        }
        sift_pg_base::guard::write_opt(is_sparse, alg == 3);
        crate::check_status(crate::status_of(err, require_lz4()))?;
        let mut rlen_bytes = [0u8; 4];
        ptr::copy_nonoverlapping(bytes.add(1).cast::<u8>(), rlen_bytes.as_mut_ptr(), 4);
        let rlen = u32::from_ne_bytes(rlen_bytes);
        if rlen == 0 || rlen / 255 > len - 5 || (rlen as usize) > PG_MAX_ALLOC_SIZE {
            return Ok(false);
        }
        let raw = palloc(rlen as usize, false);
        let (src, dst) = (
            slice::from_raw_parts(bytes.add(5).cast::<u8>(), (len - 5) as usize),
            slice::from_raw_parts_mut(raw, rlen as usize),
        );
        if !lz4_decompress_exact(src, dst) {
            crate::f2::cube::pfree(raw);
            return Ok(false);
        }
        *raw_out = raw.cast::<c_char>();
        *raw_len = rlen;
        *owned = true;
        Ok(true)
    }
}
