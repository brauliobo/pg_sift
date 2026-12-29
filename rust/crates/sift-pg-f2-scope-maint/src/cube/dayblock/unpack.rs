use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sparse_read_and_put_day(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    want: bool,
    out_slot: *mut SiftScopeCubeAccC,
    any_slot: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let mut day_cube = SiftScopeCubeAccC::default();
        if !sparse_read_day_inner(c, sh, vf, day_id, want, &raw mut day_cube, err)? {
            return Ok(false);
        }
        if want {
            let mut dc = day_cube;
            if !dayblock_put_inner(out_slot, any_slot, &mut dc, err)? {
                c.bad = true;
                return Ok(false);
            }
        }
        Ok(true)
    }
}
use super::*;
use core::ffi::c_void;
unsafe fn sday_read_cube(
    t: &SiftScopeDayTableC,
    bytes: &[u8],
    cube: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if !scube_read_slice(bytes, true, true, cube, err)? {
            return Ok(false);
        }
        if t.cap == 0 || sift_scope_shape_compatible(&t.shape, &(*cube).shape) {
            return Ok(true);
        }
        sift_scube_free(cube);
        Ok(false)
    }
}
unsafe fn wire_day_merge_mask(
    c: &mut WireCurC,
    dst: *mut SiftScopeDayTableC,
    day: i32,
    meas_mask: SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let clen = c.get_var();
        if c.bad || clen > c.avail() as u64 {
            c.bad = true;
            return SiftStatus::Ok;
        }
        let bytes = slice::from_raw_parts(c.p.cast::<u8>(), clen as usize);
        let mut cube: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let ok = sift_pg_base::try_status!(value, sday_read_cube(&*dst, bytes, &raw mut cube, err));
        if !ok {
            c.bad = true;
            return SiftStatus::Ok;
        }
        let st = crate::status_of(
            err,
            sday_merge_cube_mask_inner(dst, cube.shape, day, &cube, meas_mask),
        );
        sift_scube_free(&mut cube);
        crate::try_status!(st);
        c.p = c.p.add(clen as usize);
        SiftStatus::Ok
    })
}
unsafe fn wire_day_merge(
    c: &mut WireCurC,
    dst: *mut SiftScopeDayTableC,
    day: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe { wire_day_merge_mask(c, dst, day, mm_all()) }
}
unsafe fn wire_days_merge_range(
    c: &mut WireCurC,
    dst: *mut SiftScopeDayTableC,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let n = c.get_var();
        for _ in 0..n {
            if c.bad {
                break;
            }
            let day = wire_unzig(c.get_var()) as i32;
            if day < lo_day || day > hi_day {
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    c.bad = true;
                    break;
                }
                c.p = unsafe { c.p.add(clen as usize) };
            } else {
                crate::try_status!(unsafe {
                    crate::status_of(err, wire_day_merge_mask(c, dst, day, meas_mask))
                });
            }
        }
        SiftStatus::Ok
    })
}
unsafe fn day_walk_inner(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    want_mask: u32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    per_day: bool,
    shift: i32,
    dst: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        if (entry.flags & !SIFT_DAYBLOCK_KNOWN) != 0 || (entry.flags & SIFT_DAYBLOCK_KEY_PACK) != 0
        {
            return Ok(false);
        }
        if dst.is_null() && (entry.day_mask & want_mask) == 0 {
            return Ok(true);
        }
        let mut raw_vec = Vec::new();
        let Some(raw_slice) = dayblock_raw_inner(bytes, entry, &mut raw_vec, err)? else {
            return Ok(false);
        };
        let mut c = WireCurC::from_raw(raw_slice.as_ptr().cast::<c_char>(), raw_slice.len());
        if (entry.flags & SIFT_DAYBLOCK_SPARSE) != 0 {
            let mstart = sift_scope_day_of(sift_scope_month_start(entry.month_id));
            let (mut sh, mut vf) = (SiftScopeShapeC::default(), 0u8);
            if sparse_read_header_inner(&mut c, &mut sh, &mut vf) {
                for d in 0..31u32 {
                    if c.bad {
                        break;
                    }
                    if ((entry.day_mask >> d) & 1) == 0 {
                        continue;
                    }
                    if !dst.is_null() {
                        if !sparse_merge_day_inner(&mut c, &sh, vf, mstart + (d as i32), dst, err)?
                        {
                            break;
                        }
                    } else {
                        let at = if per_day {
                            (shift + (d as i32)) as usize
                        } else {
                            0
                        };
                        let want = ((want_mask >> d) & 1) != 0;
                        if !sparse_read_and_put_day(
                            &mut c,
                            &sh,
                            vf,
                            mstart + (d as i32),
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
        } else if !dst.is_null() {
            let mstart_day = sift_scope_day_of(sift_scope_month_start(entry.month_id));
            for d in 0..31u32 {
                if c.bad {
                    break;
                }
                if ((entry.day_mask >> d) & 1) != 0 {
                    crate::check_status(crate::status_of(
                        err,
                        wire_day_merge(&mut c, dst, mstart_day + (d as i32)),
                    ))?;
                }
            }
        } else {
            for d in 0..31u32 {
                if ((entry.day_mask >> d) & 1) == 0 {
                    continue;
                }
                let at = if per_day {
                    (shift + (d as i32)) as usize
                } else {
                    0
                };
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    c.bad = true;
                    break;
                }
                if ((want_mask >> d) & 1) != 0 {
                    let cbytes = slice::from_raw_parts(c.p.cast::<u8>(), clen as usize);
                    let mut day_cube = SiftScopeCubeAccC::default();
                    let ok = scube_read_slice(cbytes, true, true, &raw mut day_cube, err)?;
                    if !ok {
                        c.bad = true;
                        break;
                    }
                    let mut dc = day_cube;
                    if !dayblock_put_inner(out.add(at), any.add(at), &mut dc, err)? {
                        c.bad = true;
                        break;
                    }
                }
                c.p = c.p.add(clen as usize);
            }
        }
        Ok(!c.bad && c.p == c.end)
    }
}
pub unsafe fn sift_rs_f2a_dayblock_unpack_mask(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    want_mask: u32,
    out: *mut SiftScopeCubeAccC,
    any: *mut bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match day_walk_inner(
            bytes,
            &*entry,
            want_mask,
            out,
            any,
            false,
            0,
            ptr::null_mut(),
            err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_dayblock_unpack_days(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    want_mask: u32,
    shift: i32,
    day: *mut SiftScopeCubeAccC,
    has: *mut bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        match day_walk_inner(
            bytes,
            &*entry,
            want_mask,
            day,
            has,
            true,
            shift,
            ptr::null_mut(),
            err,
        ) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_l1_days_write(
    days: *const SiftScopeDayTableC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if days.is_null() {
            return SiftStatus::Ok;
        }
        let dr = &*days;
        if dr.n == 0 {
            return SiftStatus::Ok;
        }
        sift_sday_sort(days);
        let (mut dense_raw, mut cb) = (Vec::new(), Vec::new());
        crate::try_status!(crate::status_of(
            err,
            write_dense_days_vec(dr, &mut dense_raw, &mut cb)
        ));
        let mut dense_out = Vec::new();
        lz4_wrap_write_alg_vec(&dense_raw, 0, &mut dense_out);
        if !sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed) {
            let vf = sparse_analyze_inner(dr, 0, dr.n);
            let mut sp_raw = Vec::new();
            sparse_write_header_vec(&mut sp_raw, &dr.shape, vf);
            put_var(&mut sp_raw, u64::from(dr.n));
            for i in 0..dr.n {
                let did = (*dr.e.add(i as usize)).day_id;
                if i == 0 {
                    put_var(&mut sp_raw, wire_zig(i64::from(did)));
                } else {
                    let prev = (*dr.e.add((i - 1) as usize)).day_id;
                    put_var(&mut sp_raw, (i64::from(did) - i64::from(prev) - 1) as u64);
                }
                crate::try_status!(crate::status_of(
                    err,
                    sparse_write_day_vec(&mut sp_raw, dr, i, vf)
                ));
            }
            let mut sp_out = Vec::new();
            lz4_wrap_write_alg_vec(&sp_raw, 2, &mut sp_out);
            if sp_out.len() < dense_out.len() {
                return si_append(out, &sp_out, err);
            }
        }
        si_append(out, &dense_out, err)
    })
}
unsafe fn write_dense_days_vec(
    dr: &SiftScopeDayTableC,
    raw: &mut Vec<u8>,
    cb: &mut Vec<u8>,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        put_var(raw, u64::from(dr.n));
        for i in 0..dr.n {
            cb.clear();
            crate::try_status!(crate::status_of(err, sday_write_cube_vec(dr, i, cb)));
            let did = unsafe { (*dr.e.add(i as usize)).day_id };
            put_var(raw, wire_zig(i64::from(did)));
            put_var(raw, cb.len() as u64);
            raw.extend_from_slice(cb);
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_l1_days_read_range(
    bytes: *const c_char,
    len: u32,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if len == 0 {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
        let mut is_sparse = false;
        let ok = match lz4_wrap_read_ex_inner(
            bytes,
            len,
            &mut raw,
            &mut rlen,
            &mut owned,
            &mut is_sparse,
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let mut c = WireCurC::from_raw(raw, rlen as usize);
        let mut status = SiftStatus::Ok;
        let mut stopped_early = false;
        if is_sparse {
            let (mut sh, mut vf) = (SiftScopeShapeC::default(), 0u8);
            if sparse_read_header_inner(&mut c, &mut sh, &mut vf) {
                let n = c.get_var();
                let mut day_id = 0i64;
                for i in 0..n {
                    if c.bad {
                        break;
                    }
                    if i == 0 {
                        day_id = wire_unzig(c.get_var());
                    } else {
                        let dd = c.get_var();
                        if c.bad
                            || dd > i32::MAX as u64
                            || day_id + 1 + (dd as i64) > i64::from(i32::MAX)
                        {
                            c.bad = true;
                            break;
                        }
                        day_id += 1 + (dd as i64);
                    }
                    if c.bad || day_id < i64::from(i32::MIN) || day_id > i64::from(i32::MAX) {
                        c.bad = true;
                        break;
                    }
                    if day_id > i64::from(hi_day) {
                        stopped_early = true;
                        break;
                    }
                    let res = if day_id < i64::from(lo_day) {
                        sparse_read_day_inner(
                            &mut c,
                            &sh,
                            vf,
                            day_id as i32,
                            false,
                            ptr::null_mut(),
                            err,
                        )
                    } else {
                        sparse_merge_day_mask_inner(
                            &mut c,
                            &sh,
                            vf,
                            day_id as i32,
                            meas_mask,
                            dst,
                            err,
                        )
                    };
                    match res {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(st) => {
                            status = st;
                            break;
                        }
                    }
                }
            }
        } else {
            status = crate::status_of(
                err,
                wire_days_merge_range(&mut c, dst, lo_day, hi_day, meas_mask),
            );
        }
        if owned {
            pfree(raw);
        }
        crate::try_status!(status);
        *ok_out = !c.bad && (stopped_early || c.p == c.end);
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_l1_days_read(
    bytes: *const c_char,
    len: u32,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_l1_days_read_range(bytes, len, i32::MIN, i32::MAX, mm_all(), dst, ok_out)
    }
}
pub unsafe fn sift_rs_f2a_l1_excl_write(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if all.is_null() {
            return SiftStatus::Ok;
        }
        let ar = &*all;
        if ar.row_count == 0 {
            return SiftStatus::Ok;
        }
        let (mut raw, mut cb) = (Vec::new(), Vec::new());
        crate::try_status!(crate::status_of(
            err,
            scube_write_ex_vec(&mut cb, ar, ptr::null_mut(), 2)
        ));
        put_var(&mut raw, cb.len() as u64);
        raw.extend_from_slice(&cb);
        sift_smonth_sort(months);
        let mr = &*months;
        put_var(&mut raw, u64::from(mr.n));
        for i in 0..mr.n {
            let me = &*mr.e.add(i as usize);
            cb.clear();
            crate::try_status!(crate::status_of(
                err,
                scube_write_ex_vec(&mut cb, &me.cube, ptr::null_mut(), 2)
            ));
            put_var(&mut raw, wire_zig(i64::from(me.month_id)));
            put_var(&mut raw, cb.len() as u64);
            raw.extend_from_slice(&cb);
        }
        sift_sday_sort(days);
        let dr = &*days;
        crate::try_status!(crate::status_of(
            err,
            write_dense_days_vec(dr, &mut raw, &mut cb)
        ));
        let mut wrapped = Vec::new();
        lz4_wrap_write_alg_vec(&raw, 0, &mut wrapped);
        si_append(out, &wrapped, err)
    })
}
pub(crate) unsafe fn l1_excl_fold_days_range_inner(
    bytes: *const c_char,
    len: u32,
    lo_day: i32,
    hi_day: i32,
    meas_mask: SiftMeasMaskC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
        let ok = lz4_wrap_read_ex_inner(
            bytes,
            len,
            &mut raw,
            &mut rlen,
            &mut owned,
            ptr::null_mut(),
            err,
        )?;
        if !ok {
            return Ok(false);
        }
        let mut c = WireCurC::from_raw(raw, rlen as usize);
        let alen = c.get_var();
        if c.bad || alen > c.avail() as u64 {
            if owned {
                pfree(raw);
            }
            return Ok(false);
        }
        if !all.is_null() {
            let aslice = slice::from_raw_parts(c.p.cast::<u8>(), alen as usize);
            let read_ok = scube_read_slice(aslice, true, true, all, err);
            match read_ok {
                Ok(true) => {}
                Ok(false) => {
                    if owned {
                        pfree(raw);
                    }
                    return Ok(false);
                }
                Err(st) => {
                    if owned {
                        pfree(raw);
                    }
                    return Err(st);
                }
            }
        }
        c.p = c.p.add(alen as usize);
        let nm = c.get_var();
        let mut mshape = SiftScopeShapeC::default();
        let mut status = SiftStatus::Ok;
        for i in 0..nm {
            if c.bad {
                break;
            }
            let mid = wire_unzig(c.get_var()) as i32;
            let clen = c.get_var();
            if c.bad || clen > c.avail() as u64 {
                c.bad = true;
                break;
            }
            if !months.is_null() {
                let mslice = slice::from_raw_parts(c.p.cast::<u8>(), clen as usize);
                let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
                match scube_read_slice(mslice, true, true, &raw mut mc, err) {
                    Ok(true) => {
                        let compat = i == 0 || sift_scope_shape_compatible(&mc.shape, &mshape);
                        if !compat {
                            c.bad = true;
                        } else {
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_smonth_merge_cube(
                                    months,
                                    mc.shape,
                                    mid,
                                    &mc,
                                    ptr::null(),
                                ),
                            );
                        }
                        mshape = mc.shape;
                        sift_scube_free(&mut mc);
                        if !status.is_ok() {
                            break;
                        }
                    }
                    Ok(false) => {
                        c.bad = true;
                        break;
                    }
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
            }
            c.p = c.p.add(clen as usize);
        }
        if status.is_ok() {
            status = crate::status_of(
                err,
                wire_days_merge_range(&mut c, days, lo_day, hi_day, meas_mask),
            );
        }
        if owned {
            pfree(raw);
        }
        if !status.is_ok() {
            if !all.is_null() {
                sift_scube_free(all);
            }
            return Err(status);
        }
        if c.bad || c.p != c.end {
            if !all.is_null() {
                sift_scube_free(all);
            }
            return Ok(false);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn l1_excl_fold_inner(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        l1_excl_fold_days_range_inner(
            bytes,
            len,
            i32::MIN,
            i32::MAX,
            mm_all(),
            all,
            months,
            days,
            err,
        )
    }
}
pub unsafe fn sift_rs_f2a_l1_excl_fold(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        match l1_excl_fold_inner(bytes, len, all, months, days, err) {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_l1_excl_read(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_smonth_init(months);
        sift_sday_init(days);
        match l1_excl_fold_inner(bytes, len, all, months, days, err) {
            Ok(true) => {
                *ok_out = true;
                SiftStatus::Ok
            }
            Ok(false) => {
                sift_smonth_free(months);
                sift_sday_free(days);
                *ok_out = false;
                SiftStatus::Ok
            }
            Err(st) => {
                sift_smonth_free(months);
                sift_sday_free(days);
                st
            }
        }
    })
}
pub unsafe fn sift_rs_f2a_dayblock_unpack_to_table(
    bytes: *const c_char,
    er: &SiftScopeDayBlockEntryC,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let res = if (er.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
            sparse_key_walk_inner(
                bytes,
                er,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                false,
                dst,
                err,
            )
        } else {
            day_walk_inner(
                bytes,
                er,
                u32::MAX,
                ptr::null_mut(),
                ptr::null_mut(),
                false,
                0,
                dst,
                err,
            )
        };
        match res {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_scube_flatten_leaves(a: *mut SiftScopeCubeAccC) {
    unsafe {
        let ar = &mut *a;
        if ar.shape.ndims == 0 && ar.shape.nrollups == 0 && ar.shape.ndsets == 0 {
            return;
        }
        let flat = SiftScopeShapeC {
            nmeas: ar.shape.nmeas,
            float_meas: ar.shape.float_meas,
            bin_meas: ar.shape.bin_meas,
            minmax: ar.shape.minmax,
            ..SiftScopeShapeC::default()
        };
        sift_scube_free_tables(a);
        ar.shape = flat;
    }
}
pub unsafe fn sift_rs_f2a_scube_merge_leaves(
    dst: *mut SiftScopeCubeAccC,
    src_in: *const SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut wide = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
        let mut tmp = SiftScopeCubeAccC::default();
        let src = sift_scube_align_leaves(dst, src_in, &raw mut tmp, wide.as_mut_ptr());
        let (dr, sr) = (&mut *dst, &*src);
        let s = dr.shape;
        if s.nmeas != sr.shape.nmeas
            || !mm_eq(s.float_meas, sr.shape.float_meas)
            || !mm_eq(s.bin_meas, sr.shape.bin_meas)
        {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope cube leaf merge: measure shapes differ",
            );
        }
        crate::f2::cube::cube::ops::scube_fold_leaves_and_time(dst, src);
        SiftStatus::Ok
    })
}
