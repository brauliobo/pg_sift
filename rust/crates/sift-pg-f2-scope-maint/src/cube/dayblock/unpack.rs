use super::*;
use crate::cube::cube::CubeGuard;
use crate::cube::out::ScopeOut;

unsafe fn wire_day_merge_mask(
    c: &mut WireCursor<'_>,
    dst: &mut SiftScopeDayTableC,
    day: i32,
    meas_mask: SiftMeasMaskC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let clen = c.get_var();
        if c.bad || clen > c.avail() as u64 {
            c.bad = true;
            return Ok(());
        }
        let bytes = &c.remaining()[..clen as usize];
        let Some(cube) = scube_read_slice(bytes, true, true)? else {
            c.bad = true;
            return Ok(());
        };
        if dst.cap != 0 && !sift_scope_shape_compatible(&dst.shape, &cube.0.shape) {
            c.bad = true;
            return Ok(());
        }
        sday_merge_cube_mask_inner(dst, cube.0.shape, day, &cube.0, meas_mask)?;
        c.skip_bytes(clen as usize);
        Ok(())
    }
}
unsafe fn wire_days_merge_range(
    c: &mut WireCursor<'_>,
    dst: &mut SiftScopeDayTableC,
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
            c.skip_bytes(clen as usize);
        } else {
            unsafe { wire_day_merge_mask(c, dst, day, meas_mask) }?;
        }
    }
    Ok(())
}
pub(crate) enum DayDestination<'a> {
    Table(&'a mut SiftScopeDayTableC),
    Cubes { first: i32, last: i32, cubes: &'a mut [SiftScopeCubeAccC], filled: &'a mut [bool] },
}
impl<'a> DayDestination<'a> {
    pub(crate) unsafe fn cubes(first: i32, last: i32, out: *mut SiftScopeCubeAccC, flags: *mut bool) -> Self {
        let len = (i64::from(last) - i64::from(first) + 1) as usize;
        unsafe { Self::Cubes { first, last, cubes: opt_slice_mut(out, len), filled: opt_slice_mut(flags, len) } }
    }

    pub(crate) fn aggregate(first: i32, last: i32, out: &'a mut SiftScopeCubeAccC, any: &'a mut bool) -> Self {
        Self::Cubes { first, last, cubes: core::slice::from_mut(out), filled: core::slice::from_mut(any) }
    }

    fn wants(&self, day: i32) -> bool {
        match self {
            Self::Table(_) => true,
            Self::Cubes { first, last, .. } => (*first..=*last).contains(&day),
        }
    }

    unsafe fn put(&mut self, day: i32, cube: CubeGuard) -> Result<bool, SiftError> {
        match self {
            Self::Table(dst) => {
                if dst.cap != 0 && !sift_scope_shape_compatible(&dst.shape, &cube.0.shape) {
                    return Ok(false);
                }
                sday_merge_cube_mask_inner(dst, cube.0.shape, day, &cube.0, mm_all())?;
            }
            Self::Cubes { first, cubes, filled, .. } => {
                let i = if cubes.len() == 1 { 0 } else { (i64::from(day) - i64::from(*first)) as usize };
                let slot = &mut cubes[i];
                if filled[i] {
                    if !sift_scope_shape_compatible(&slot.shape, &cube.0.shape) {
                        return Ok(false);
                    }
                    unsafe { scube_merge_inner(slot, &cube.0)? };
                } else {
                    *slot = cube.into_inner();
                    filled[i] = true;
                }
            }
        }
        Ok(true)
    }

    pub(crate) unsafe fn read_sparse(
        &mut self,
        c: &mut WireCursor<'_>,
        sh: &SiftScopeShapeC,
        vf: u8,
        day: i32,
    ) -> Result<bool, SiftError> {
        unsafe {
            if !self.wants(day) {
                return sparse_read_day_inner(c, sh, vf, day, None);
            }
            let mut cube = CubeGuard::default();
            if !sparse_read_day_inner(c, sh, vf, day, Some(&mut cube.0))? || !self.put(day, cube)? {
                c.bad = true;
                return Ok(false);
            }
            Ok(true)
        }
    }

    unsafe fn read_dense(&mut self, c: &mut WireCursor<'_>, day: i32) -> Result<bool, SiftError> {
        unsafe {
            let len = c.get_var();
            if c.bad || len > c.avail() as u64 {
                return Ok(false);
            }
            if self.wants(day) {
                let bytes = &c.remaining()[..len as usize];
                let Some(cube) = scube_read_slice(bytes, true, true)? else { return Ok(false) };
                if !self.put(day, cube)? {
                    return Ok(false);
                }
            }
            c.skip_bytes(len as usize);
            Ok(true)
        }
    }
}

pub(crate) unsafe fn day_walk_inner(
    bytes: &[u8],
    entry: &SiftScopeDayBlockEntryC,
    target: &mut DayDestination<'_>,
) -> Result<bool, SiftError> {
    if (entry.flags & !SIFT_DAYBLOCK_KNOWN) != 0 {
        return Ok(false);
    }
    let mut raw_vec = Vec::new();
    let Some(raw) = dayblock_raw_inner(bytes, entry, &mut raw_vec)? else { return Ok(false) };
    let mut c = WireCursor::new(&raw);
    if entry.flags & SIFT_DAYBLOCK_KEY_PACK != 0 {
        return unsafe { sparse_key_walk_inner(&mut c, entry, target) };
    }
    let sparse = entry.flags & SIFT_DAYBLOCK_SPARSE != 0;
    let (mut sh, mut vf) = (SiftScopeShapeC::default(), 0);
    if sparse && !sparse_read_header_inner(&mut c, &mut sh, &mut vf) {
        return Ok(false);
    }
    let start = sift_scope_day_of(sift_scope_month_start(entry.month_id));
    for d in 0..31 {
        if (entry.day_mask >> d) & 1 == 0 {
            continue;
        }
        let day = start + d;
        let ok =
            unsafe { if sparse { target.read_sparse(&mut c, &sh, vf, day)? } else { target.read_dense(&mut c, day)? } };
        if !ok {
            return Ok(false);
        }
    }
    Ok(!c.bad && c.is_empty())
}
pub fn sift_rs_f2a_l1_days_write(
    dr: &mut SiftScopeDayTableC,
    out: &mut dyn ScopeOut,
) -> Result<(), sift_host::SiftError> {
    use sift_f2_cube::day_pack_policy::DayPackMode;
    if dr.n == 0 {
        return Ok(());
    }
    dr.sort();
    let force_dense = sift_test_scope_force_dense.load(core::sync::atomic::Ordering::Relaxed);
    let (mode, vf) = pack::day_pack_mode_for_range(dr, 0, dr.n, force_dense);
    let mut sp_out = Vec::new();
    if mode != DayPackMode::DenseOnly {
        let mut sp_raw = Vec::new();
        sparse_write_header_vec(&mut sp_raw, &dr.shape, vf);
        put_var(&mut sp_raw, u64::from(dr.n));
        let entries = dr.entries();
        for (i, de) in entries.iter().enumerate() {
            if i == 0 {
                put_var(&mut sp_raw, wire_zig(i64::from(de.day_id)));
            } else {
                put_var(&mut sp_raw, (i64::from(de.day_id) - i64::from(entries[i - 1].day_id) - 1) as u64);
            }
            sparse_write_day_vec(&mut sp_raw, dr, i as u32, vf)?;
        }
        lz4_wrap_write_alg_vec(&sp_raw, 2, &mut sp_out);
        if mode == DayPackMode::SparseOnly {
            return out.append(&sp_out);
        }
    }
    let (mut dense_raw, mut cb) = (Vec::new(), Vec::new());
    write_dense_days_vec(dr, &mut dense_raw, &mut cb)?;
    let mut dense_out = Vec::new();
    lz4_wrap_write_alg_vec(&dense_raw, 0, &mut dense_out);
    if mode == DayPackMode::TrialBoth && sp_out.len() < dense_out.len() {
        return out.append(&sp_out);
    }
    out.append(&dense_out)
}
fn write_dense_days_vec(
    dr: &SiftScopeDayTableC,
    raw: &mut Vec<u8>,
    cb: &mut Vec<u8>,
) -> Result<(), sift_host::SiftError> {
    put_var(raw, u64::from(dr.n));
    for (i, de) in dr.entries().iter().enumerate() {
        cb.clear();
        sday_write_cube_vec(dr, i as u32, cb)?;
        put_var(raw, wire_zig(i64::from(de.day_id)));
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
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len == 0 {
            *ok_out = true;
            return Ok(());
        }
        let (mut raw, mut rlen, mut owned) = (ptr::null_mut(), 0u32, false);
        let mut is_sparse = false;
        let ok = lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, &mut is_sparse)?;
        if !ok {
            *ok_out = false;
            return Ok(());
        }
        let mut c = WireCursor::new(sift_pg_base::guard::opt_slice(raw.cast(), rlen as usize));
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
                        if c.bad || dd > i32::MAX as u64 || day_id + 1 + (dd as i64) > i64::from(i32::MAX) {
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
                        sparse_read_day_inner(&mut c, &sh, vf, day_id as i32, None)
                    } else {
                        sparse_merge_day_mask_inner(&mut c, &sh, vf, day_id as i32, meas_mask, &mut *dst)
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
            status = wire_days_merge_range(&mut c, &mut *dst, lo_day, hi_day, meas_mask);
        }
        if owned {
            pfree(raw);
        }
        status?;
        *ok_out = !c.bad && (stopped_early || c.is_empty());
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_l1_days_read(
    bytes: *const c_char,
    len: u32,
    dst: &mut SiftScopeDayTableC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_f2a_l1_days_read_range(bytes, len, i32::MIN, i32::MAX, mm_all(), dst, ok_out) }
}
pub unsafe fn sift_rs_f2a_l1_excl_write(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    out: &mut dyn ScopeOut,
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
        scube_write_ex_vec(&mut cb, ar, None, 2)?;
        put_var(&mut raw, cb.len() as u64);
        raw.extend_from_slice(&cb);
        sift_smonth_sort(months);
        let mr = &*months;
        put_var(&mut raw, u64::from(mr.n));
        let e_s = sift_pg_base::guard::opt_slice(mr.e, (mr.n) as usize);
        for i in 0..mr.n {
            let me = &e_s[i as usize];
            cb.clear();
            scube_write_ex_vec(&mut cb, &me.cube, None, 2)?;
            put_var(&mut raw, wire_zig(i64::from(me.month_id)));
            put_var(&mut raw, cb.len() as u64);
            raw.extend_from_slice(&cb);
        }
        sift_sday_sort(days);
        let dr = &*days;
        write_dense_days_vec(dr, &mut raw, &mut cb)?;
        let mut wrapped = Vec::new();
        lz4_wrap_write_alg_vec(&raw, 0, &mut wrapped);
        out.append(&wrapped)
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
        let ok = lz4_wrap_read_ex_inner(bytes, len, &mut raw, &mut rlen, &mut owned, ptr::null_mut())?;
        if !ok {
            return Ok(false);
        }
        let mut c = WireCursor::new(sift_pg_base::guard::opt_slice(raw.cast(), rlen as usize));
        let alen = c.get_var();
        if c.bad || alen > c.avail() as u64 {
            if owned {
                pfree(raw);
            }
            return Ok(false);
        }
        if !all.is_null() {
            let aslice = &c.remaining()[..alen as usize];
            match scube_read_slice(aslice, true, true) {
                Ok(Some(cube)) => all.write(cube.into_inner()),
                Ok(None) => {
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
        c.skip_bytes(alen as usize);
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
                let mslice = &c.remaining()[..clen as usize];
                match scube_read_slice(mslice, true, true) {
                    Ok(Some(cube)) => {
                        let mc = &cube.0;
                        let compat = i == 0 || sift_scope_shape_compatible(&mc.shape, &mshape);
                        if !compat {
                            c.bad = true;
                        } else {
                            status = sift_rs_f2a_smonth_merge_cube(months, mc.shape, mid, mc);
                        }
                        mshape = mc.shape;

                        if status.is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        c.bad = true;
                        break;
                    }
                    Err(e) => {
                        status = Err(e);
                        break;
                    }
                }
            }
            c.skip_bytes(clen as usize);
        }
        if status.is_ok() {
            status = wire_days_merge_range(&mut c, &mut *days, lo_day, hi_day, meas_mask);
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
        if c.bad || !c.is_empty() {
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
    days: &mut SiftScopeDayTableC,
) -> Result<bool, sift_host::SiftError> {
    unsafe { l1_excl_fold_days_range_inner(bytes, len, i32::MIN, i32::MAX, mm_all(), all, months, days) }
}
pub unsafe fn sift_rs_f2a_l1_excl_fold(
    bytes: *const c_char,
    len: u32,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
    ok_out: &mut bool,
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
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_smonth_init(months);
        sift_sday_init(days);
        match l1_excl_fold_inner(bytes, len, all, months, &mut *days) {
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
    bytes: &[u8],
    entry: &SiftScopeDayBlockEntryC,
    dst: &mut SiftScopeDayTableC,
) -> Result<bool, SiftError> {
    unsafe { day_walk_inner(bytes, entry, &mut DayDestination::Table(dst)) }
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
    dr: &mut SiftScopeCubeAccC,
    src: &SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if dr.shape.nmeas < src.shape.nmeas {
            crate::cube::dim::scube_widen_inner(dr, &src.shape)?;
        }
        let mut wide;
        let tmp;
        let sr = if src.shape.nmeas < dr.shape.nmeas {
            wide = [SiftScopeLeafAggC::default(); SIFT_SCOPE_MEAS_CAP as usize];
            let shape = SiftScopeShapeC {
                nmeas: dr.shape.nmeas,
                float_meas: dr.shape.float_meas,
                bin_meas: dr.shape.bin_meas,
                minmax: src.shape.minmax,
                ..Default::default()
            };
            for m in 0..u32::from(src.shape.nmeas) {
                wide[m as usize] = crate::cube::extrema::leaf_at(src, m);
            }
            sift_sday_null_leaves(&shape, wide.as_mut_ptr(), u32::from(src.shape.nmeas), src.row_count);
            tmp = SiftScopeCubeAccC {
                shape,
                leaf: wide.as_mut_ptr(),
                null_leaves: Default::default(),
                dim: Default::default(),
                rollup: Default::default(),
                dset: Default::default(),
                ..*src
            };
            &tmp
        } else {
            src
        };
        let s = dr.shape;
        if s.nmeas != sr.shape.nmeas
            || !mm_eq(s.float_meas, sr.shape.float_meas)
            || !mm_eq(s.bin_meas, sr.shape.bin_meas)
        {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope cube leaf merge: measure shapes differ"));
        }
        crate::f2::cube::cube::ops::scube_fold_leaves_and_time(dr, sr)
    }
}
