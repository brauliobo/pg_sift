use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sparse_read_and_put_day(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    want: bool,
    out_slot: *mut SiftScopeCubeAccC,
    any_slot: *mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut day_cube = SiftScopeCubeAccC::default();
        if !sparse_read_day_inner(c, sh, vf, day_id, want, &raw mut day_cube)? {
            return Ok(false);
        }
        if want {
            let mut dc = day_cube;
            if !dayblock_put_inner(out_slot, any_slot, &mut dc)? {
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !scube_read_slice(bytes, true, true, cube)? {
            return Ok(false);
        }
        if t.cap == 0 || sift_scope_shape_compatible(&t.shape, &(&*cube).shape) {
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
    unsafe {
        let clen = c.get_var();
        if c.bad || clen > c.avail() as u64 {
            c.bad = true;
            return Ok(());
        }
        let bytes = sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), clen as usize);
        let mut cube: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let ok = sday_read_cube(&*dst, bytes, &raw mut cube)?;
        if !ok {
            c.bad = true;
            return Ok(());
        }
        let res = sday_merge_cube_mask_inner(dst, cube.shape, day, &cube, meas_mask);
        sift_scube_free(&mut cube);
        res?;
        c.p = c.p.add(clen as usize);
        Ok(())
    }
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
            unsafe { wire_day_merge_mask(c, dst, day, meas_mask) }?;
        }
    }
    Ok(())
}
enum DayDestination {
    Table(*mut SiftScopeDayTableC),
    Cubes(DaySlots),
}
enum DaySlots {
    Aggregate(*mut SiftScopeCubeAccC, *mut bool),
    Days(*mut SiftScopeCubeAccC, *mut bool, i32),
}
impl DaySlots {
    unsafe fn slot(&self, day: u32) -> (*mut SiftScopeCubeAccC, *mut bool) {
        match *self {
            Self::Days(cubes, flags, shift) => {
                let at = (shift + day as i32) as usize;
                unsafe { (cubes.add(at), flags.add(at)) }
            }
            Self::Aggregate(cube, flag) => (cube, flag),
        }
    }
}
unsafe fn day_walk_inner(
    bytes: *const c_char,
    entry: &SiftScopeDayBlockEntryC,
    want_mask: u32,
    target: DayDestination,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if (entry.flags & !SIFT_DAYBLOCK_KNOWN) != 0 || (entry.flags & SIFT_DAYBLOCK_KEY_PACK) != 0
        {
            return Ok(false);
        }
        if !matches!(target, DayDestination::Table(_)) && (entry.day_mask & want_mask) == 0 {
            return Ok(true);
        }
        let mut raw_vec = Vec::new();
        let Some(raw_slice) = dayblock_raw_inner(bytes, entry, &mut raw_vec)? else {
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
                    if let DayDestination::Table(dst) = target {
                        if !sparse_merge_day_inner(&mut c, &sh, vf, mstart + (d as i32), dst)? {
                            break;
                        }
                    } else if let DayDestination::Cubes(slots) = &target {
                        let want = ((want_mask >> d) & 1) != 0;
                        let (cube, any) = if want {
                            slots.slot(d)
                        } else {
                            (ptr::null_mut(), ptr::null_mut())
                        };
                        if !sparse_read_and_put_day(
                            &mut c,
                            &sh,
                            vf,
                            mstart + (d as i32),
                            want,
                            cube,
                            any,
                        )? {
                            break;
                        }
                    }
                }
            }
        } else if let DayDestination::Table(dst) = target {
            let mstart_day = sift_scope_day_of(sift_scope_month_start(entry.month_id));
            for d in 0..31u32 {
                if c.bad {
                    break;
                }
                if ((entry.day_mask >> d) & 1) != 0 {
                    wire_day_merge(&mut c, dst, mstart_day + (d as i32))?;
                }
            }
        } else if let DayDestination::Cubes(slots) = &target {
            for d in 0..31u32 {
                if ((entry.day_mask >> d) & 1) == 0 {
                    continue;
                }
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    c.bad = true;
                    break;
                }
                if ((want_mask >> d) & 1) != 0 {
                    let cbytes = sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), clen as usize);
                    let mut day_cube = SiftScopeCubeAccC::default();
                    let ok = scube_read_slice(cbytes, true, true, &raw mut day_cube)?;
                    if !ok {
                        c.bad = true;
                        break;
                    }
                    let mut dc = day_cube;
                    let (cube, any) = slots.slot(d);
                    if !dayblock_put_inner(cube, any, &mut dc)? {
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
    unsafe {
        *ok_out = day_walk_inner(
            bytes,
            &*entry,
            want_mask,
            DayDestination::Cubes(DaySlots::Aggregate(out, any)),
        )?;
        Ok(())
    }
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
    unsafe {
        *ok_out = day_walk_inner(
            bytes,
            &*entry,
            want_mask,
            DayDestination::Cubes(DaySlots::Days(day, has, shift)),
        )?;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_l1_days_write(
    days: *const SiftScopeDayTableC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    use sift_f2_cube::day_pack_policy::DayPackMode;
    unsafe {
        if days.is_null() {
            return Ok(());
        }
        let dr = &*days;
        if dr.n == 0 {
            return Ok(());
        }
        sift_sday_sort(days);
        let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
        let (mode, vf) = pack::day_pack_mode_for_range(dr, 0, dr.n, force_dense);
        let mut sp_out = Vec::new();
        if mode != DayPackMode::DenseOnly {
            let mut sp_raw = Vec::new();
            sparse_write_header_vec(&mut sp_raw, &dr.shape, vf);
            put_var(&mut sp_raw, u64::from(dr.n));
            for i in 0..dr.n {
                let did = sift_pg_base::guard::opt_slice(dr.e, dr.n as usize)[i as usize].day_id;
                if i == 0 {
                    put_var(&mut sp_raw, wire_zig(i64::from(did)));
                } else {
                    let prev = sift_pg_base::guard::opt_slice(dr.e, dr.n as usize)
                        [(i - 1) as usize]
                        .day_id;
                    put_var(&mut sp_raw, (i64::from(did) - i64::from(prev) - 1) as u64);
                }
                sparse_write_day_vec(&mut sp_raw, dr, i, vf)?;
            }
            lz4_wrap_write_alg_vec(&sp_raw, 2, &mut sp_out);
            if mode == DayPackMode::SparseOnly {
                return si_append(out, &sp_out);
            }
        }
        let (mut dense_raw, mut cb) = (Vec::new(), Vec::new());
        write_dense_days_vec(dr, &mut dense_raw, &mut cb)?;
        let mut dense_out = Vec::new();
        lz4_wrap_write_alg_vec(&dense_raw, 0, &mut dense_out);
        if mode == DayPackMode::TrialBoth && sp_out.len() < dense_out.len() {
            return si_append(out, &sp_out);
        }
        si_append(out, &dense_out)
    }
}
unsafe fn write_dense_days_vec(
    dr: &SiftScopeDayTableC,
    raw: &mut Vec<u8>,
    cb: &mut Vec<u8>,
) -> Result<(), sift_host::SiftError> {
    put_var(raw, u64::from(dr.n));
    for i in 0..dr.n {
        cb.clear();
        sday_write_cube_vec(dr, i, cb)?;
        let did = unsafe { sift_pg_base::guard::opt_slice(dr.e, dr.n as usize)[i as usize].day_id };
        put_var(raw, wire_zig(i64::from(did)));
        put_var(raw, cb.len() as u64);
        raw.extend_from_slice(cb);
    }
    Ok(())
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
    unsafe {
        if len == 0 {
            *ok_out = true;
            return Ok(());
        }
        let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
        let mut is_sparse = false;
        let ok =
            lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, &mut is_sparse)?;
        if !ok {
            *ok_out = false;
            return Ok(());
        }
        let mut c = WireCurC::from_raw(raw, rlen as usize);
        let mut status: Result<(), sift_host::SiftError> = Ok(());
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
                        )
                    } else {
                        sparse_merge_day_mask_inner(&mut c, &sh, vf, day_id as i32, meas_mask, dst)
                    };
                    match res {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => {
                            status = Err(e);
                            break;
                        }
                    }
                }
            }
        } else {
            status = wire_days_merge_range(&mut c, dst, lo_day, hi_day, meas_mask);
        }
        if owned {
            pfree(raw);
        }
        status?;
        *ok_out = !c.bad && (stopped_early || c.p == c.end);
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_l1_days_read(
    bytes: *const c_char,
    len: u32,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_l1_days_read_range(bytes, len, i32::MIN, i32::MAX, mm_all(), dst, ok_out) }
}
pub unsafe fn sift_rs_f2a_l1_excl_write(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if all.is_null() {
            return Ok(());
        }
        let ar = &*all;
        if ar.row_count == 0 {
            return Ok(());
        }
        let (mut raw, mut cb) = (Vec::new(), Vec::new());
        scube_write_ex_vec(&mut cb, ar, ptr::null_mut(), 2)?;
        put_var(&mut raw, cb.len() as u64);
        raw.extend_from_slice(&cb);
        sift_smonth_sort(months);
        let mr = &*months;
        put_var(&mut raw, u64::from(mr.n));
        let e_s = sift_pg_base::guard::opt_slice(mr.e, (mr.n) as usize);
        for i in 0..mr.n {
            let me = &e_s[i as usize];
            cb.clear();
            scube_write_ex_vec(&mut cb, &me.cube, ptr::null_mut(), 2)?;
            put_var(&mut raw, wire_zig(i64::from(me.month_id)));
            put_var(&mut raw, cb.len() as u64);
            raw.extend_from_slice(&cb);
        }
        sift_sday_sort(days);
        let dr = &*days;
        write_dense_days_vec(dr, &mut raw, &mut cb)?;
        let mut wrapped = Vec::new();
        lz4_wrap_write_alg_vec(&raw, 0, &mut wrapped);
        si_append(out, &wrapped)
    }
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
        let ok =
            lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, ptr::null_mut())?;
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
            let aslice = sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), alen as usize);
            match scube_read_slice(aslice, true, true, all) {
                Ok(true) => {}
                Ok(false) => {
                    if owned {
                        pfree(raw);
                    }
                    return Ok(false);
                }
                Err(e) => {
                    if owned {
                        pfree(raw);
                    }
                    return Err(e);
                }
            }
        }
        c.p = c.p.add(alen as usize);
        let nm = c.get_var();
        let mut mshape = SiftScopeShapeC::default();
        let mut status: Result<(), sift_host::SiftError> = Ok(());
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
                let mslice = sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), clen as usize);
                let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
                match scube_read_slice(mslice, true, true, &raw mut mc) {
                    Ok(true) => {
                        let compat = i == 0 || sift_scope_shape_compatible(&mc.shape, &mshape);
                        if !compat {
                            c.bad = true;
                        } else {
                            status = sift_rs_f2a_smonth_merge_cube(
                                months,
                                mc.shape,
                                mid,
                                &mc,
                                ptr::null(),
                            );
                        }
                        mshape = mc.shape;
                        sift_scube_free(&mut mc);
                        if status.is_err() {
                            break;
                        }
                    }
                    Ok(false) => {
                        c.bad = true;
                        break;
                    }
                    Err(e) => {
                        status = Err(e);
                        break;
                    }
                }
            }
            c.p = c.p.add(clen as usize);
        }
        if status.is_ok() {
            status = wire_days_merge_range(&mut c, days, lo_day, hi_day, meas_mask);
        }
        if owned {
            pfree(raw);
        }
        if let Err(e) = status {
            if !all.is_null() {
                sift_scube_free(all);
            }
            return Err(e);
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        l1_excl_fold_days_range_inner(bytes, len, i32::MIN, i32::MAX, mm_all(), all, months, days)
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
    unsafe {
        *ok_out = l1_excl_fold_inner(bytes, len, all, months, days)?;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_l1_excl_read(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_smonth_init(months);
        sift_sday_init(days);
        match l1_excl_fold_inner(bytes, len, all, months, days) {
            Ok(true) => {
                *ok_out = true;
                Ok(())
            }
            Ok(false) => {
                sift_smonth_free(months);
                sift_sday_free(days);
                *ok_out = false;
                Ok(())
            }
            Err(e) => {
                sift_smonth_free(months);
                sift_sday_free(days);
                Err(e)
            }
        }
    }
}
pub unsafe fn sift_rs_f2a_dayblock_unpack_to_table(
    bytes: *const c_char,
    er: &SiftScopeDayBlockEntryC,
    dst: *mut SiftScopeDayTableC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = if (er.flags & SIFT_DAYBLOCK_KEY_PACK) != 0 {
            sparse_key_walk_inner(
                bytes,
                er,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                false,
                dst,
            )?
        } else {
            day_walk_inner(bytes, er, u32::MAX, DayDestination::Table(dst))?
        };
        Ok(())
    }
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
    unsafe {
        let mut wide =
            core::mem::MaybeUninit::<[SiftScopeLeafAggC; SIFT_SCOPE_MEAS_CAP as usize]>::uninit();
        let mut tmp = SiftScopeCubeAccC::default();
        let src = sift_scube_align_leaves(
            dst,
            src_in,
            &raw mut tmp,
            wide.as_mut_ptr().cast::<SiftScopeLeafAggC>(),
        );
        let (dr, sr) = (&mut *dst, &*src);
        let s = dr.shape;
        if s.nmeas != sr.shape.nmeas
            || !mm_eq(s.float_meas, sr.shape.float_meas)
            || !mm_eq(s.bin_meas, sr.shape.bin_meas)
        {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope cube leaf merge: measure shapes differ",
            ));
        }
        crate::f2::cube::cube::ops::scube_fold_leaves_and_time(dst, src);
        Ok(())
    }
}
