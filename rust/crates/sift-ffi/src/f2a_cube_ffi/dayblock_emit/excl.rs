use super::*;

pub(super) unsafe fn dir_push<T>(
    dir_mcxt: *mut HostMemCtx,
    arr: *mut *mut T,
    n: *mut u32,
    cap: *mut u32,
    init_cap: u32,
    val: T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arr`, `n`, `cap` are valid caller pointers.
    unsafe {
        if *n == *cap {
            match dir_grow_huge(dir_mcxt, *arr, &mut *cap, init_cap, err) {
                Ok(p) => *arr = p,
                Err(st) => return st,
            }
        }
        *(*arr).add(*n as usize) = val;
        *n += 1;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn copy_excl_from_meta(
    m: *const c_void,
    old_ord: u32,
    new_ord: u32,
    out: *mut c_void,
    base: u64,
    keys: *mut *mut SiftScopeExclKeyC,
    nk: *mut u32,
    ck: *mut u32,
    years: *mut *mut SiftScopeYearCellC,
    ny: *mut u32,
    cy: *mut u32,
    months: *mut *mut SiftScopeExclMonthCellC,
    nm: *mut u32,
    cm: *mut u32,
    dbs: *mut *mut SiftScopeDayBlockEntryC,
    ndb: *mut u32,
    cdb: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut l2_year: *const c_void = ptr::null();
    let mut dayblocks: *const c_void = ptr::null();
    let mut excl: *const c_void = ptr::null();
    // SAFETY: queries sections from `m`.
    unsafe { sift_f2a_meta_dayblock_emit_secs(m, &mut l2_year, &mut dayblocks, &mut excl) };
    // SAFETY: reads trailing excl footer.
    let Some((slen, ft)) =
        (match unsafe { crate::f2a_cube_ffi::read_sec_tail_pod::<SiftScopeExclFooterC>(excl, err) }
        {
            Ok(v) => v,
            Err(st) => return st,
        })
    else {
        return SiftStatus::Ok;
    };
    if ft.nkeys == 0
        || ft.keys_off > slen
        || ft.years_off > slen
        || ft.months_off > slen
        || ft.dayblocks_off > slen
    {
        return SiftStatus::Ok;
    }
    let ek_sz = size_of::<SiftScopeExclKeyC>() as u64;
    // SAFETY: finds key in excl directory.
    let at_key = match unsafe { first_of_key(excl, ft.keys_off, ft.nkeys, ek_sz, old_ord, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if at_key == ft.nkeys {
        return SiftStatus::Ok;
    }
    // SAFETY: reads excl key entry.
    let mut ek: SiftScopeExclKeyC = match unsafe {
        crate::f2a_cube_ffi::read_pod(excl, ft.keys_off + u64::from(at_key) * ek_sz, err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if ek.key_ord != old_ord {
        return SiftStatus::Ok;
    }
    // SAFETY: reads write offset.
    let at = unsafe { sift_f2a_write_len(out) } - base;
    // SAFETY: reads `ny` and `nm`.
    let (y_base, m_base) = unsafe { (*ny, *nm) };
    // SAFETY: copies or rebinds all-time excluded cube.
    ek.all_len =
        match unsafe { copy_or_rebind_cube(out, m, excl, ek.all_off, ek.all_len, opt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    ek.all_off = at;

    let ctx = ExclCopyCtx {
        m,
        excl,
        out,
        base,
        dir_mcxt,
        opt,
        err,
    };
    // SAFETY: copies excluded year cells.
    let st = unsafe {
        ctx.copy_cells(
            (ft.years_off, ek.year_dir_off, ek.nyears),
            (years, ny, cy, 32),
            |yc| (yc.cube_off, yc.cube_len),
            |yc, at, len| {
                yc.key_ord = new_ord;
                yc.cube_off = at;
                yc.cube_len = len;
            },
        )
    };
    crate::try_status!(st);
    ek.year_dir_off = y_base;
    // SAFETY: copies excluded month cells.
    let st = unsafe {
        ctx.copy_cells(
            (ft.months_off, ek.month_dir_off, ek.nmonths),
            (months, nm, cm, 64),
            |mc| (mc.cube_off, mc.cube_len),
            |mc, at, len| {
                mc.cube_off = at;
                mc.cube_len = len;
            },
        )
    };
    crate::try_status!(st);
    ek.month_dir_off = m_base;
    ek.key_ord = new_ord;

    // SAFETY: copies excluded dayblocks.
    crate::try_status!(unsafe {
        copy_dayblock_run(
            excl,
            ft.dayblocks_off,
            ft.ndayblocks,
            old_ord,
            new_ord,
            out,
            base,
            dbs,
            ndb,
            cdb,
            dir_mcxt,
            err,
        )
    });
    // SAFETY: appends `ek` to `keys`.
    unsafe { dir_push(dir_mcxt, keys, nk, ck, 32, ek, err) }
}

struct ExclCopyCtx {
    m: *const c_void,
    excl: *const c_void,
    out: *mut c_void,
    base: u64,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
}

impl ExclCopyCtx {
    unsafe fn copy_cells<T: Default>(
        &self,
        (dir_off, first, count): (u64, u32, u16),
        (cells, n, cap, init_cap): (*mut *mut T, *mut u32, *mut u32, u32),
        mut get_cube: impl FnMut(&T) -> (u64, u32),
        mut set_cube: impl FnMut(&mut T, u64, u32),
    ) -> SiftStatus {
        let sz = size_of::<T>() as u64;
        for j in 0..u32::from(count) {
            // SAFETY: reads cell `j` from `self.excl`.
            let mut cell: T = match unsafe {
                crate::f2a_cube_ffi::read_pod(
                    self.excl,
                    dir_off + u64::from(first + j) * sz,
                    self.err,
                )
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            // SAFETY: reads write offset.
            let at = unsafe { sift_f2a_write_len(self.out) } - self.base;
            let (off, len) = get_cube(&cell);
            // SAFETY: copies or rebinds cell cube.
            let new_len = match unsafe {
                copy_or_rebind_cube(self.out, self.m, self.excl, off, len, self.opt, self.err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            set_cube(&mut cell, at, new_len);
            // SAFETY: appends to `cells`.
            crate::try_status!(unsafe {
                dir_push(self.dir_mcxt, cells, n, cap, init_cap, cell, self.err)
            });
        }
        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn emit_year_table_cells(
    key_ord: u32,
    yt: &crate::f2a_cube_ffi::abi::SiftScopeYearTableC,
    out: *mut c_void,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    init_cap: u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for j in 0..yt.n {
        // SAFETY: `j < yt.n`.
        let ye = unsafe { &*yt.e.add(j as usize) };
        // SAFETY: streams year cube at current offset.
        let (at, clen) = match unsafe { stream_cube_at(out, base, &ye.cube, opt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let cell = SiftScopeYearCellC {
            key_ord,
            year: ye.year,
            cube_off: at,
            cube_len: clen,
            pad: 0,
        };
        // SAFETY: appends year cell.
        crate::try_status!(unsafe { dir_push(dir_mcxt, cells, nc, cap, init_cap, cell, err) });
    }
    SiftStatus::Ok
}

unsafe fn stream_cube_at(
    out: *mut c_void,
    base: u64,
    cube: &SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<(u64, u32), SiftStatus> {
    // SAFETY: reads write offset.
    let at = unsafe { sift_f2a_write_len(out) } - base;
    // SAFETY: streams cube.
    let clen = unsafe { stream_cube(out, cube, opt, err) }?;
    Ok((at, clen))
}
///
/// # Safety
/// Pointers must be valid for their roles.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_emit_excl_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut c_void,
    base: u64,
    keys: *mut *mut SiftScopeExclKeyC,
    nk: *mut u32,
    ck: *mut u32,
    years: *mut *mut SiftScopeYearCellC,
    ny: *mut u32,
    cy: *mut u32,
    months: *mut *mut SiftScopeExclMonthCellC,
    nm: *mut u32,
    cm: *mut u32,
    dbs: *mut *mut SiftScopeDayBlockEntryC,
    ndb: *mut u32,
    cdb: *mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r` is valid.
    let rr = unsafe { &*r };
    if rr.excl.is_null() && !rr.from.is_null() {
        // SAFETY: copies excluded key from base summary.
        return unsafe {
            copy_excl_from_meta(
                rr.from,
                rr.from_ord,
                key_ord,
                out,
                base,
                keys,
                nk,
                ck,
                years,
                ny,
                cy,
                months,
                nm,
                cm,
                dbs,
                ndb,
                cdb,
                dir_mcxt,
                opt,
                err,
            )
        };
    }
    if rr.excl.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `rr.excl` is non-null.
    let ex = unsafe { &*rr.excl };
    if ex.all.row_count == 0 {
        return SiftStatus::Ok;
    }
    let mut ek = SiftScopeExclKeyC {
        key_ord,
        ..SiftScopeExclKeyC::default()
    };
    if (rr.root.flags & SIFT_L2_PART_LOCAL) != 0 {
        if (ex.ring_excl_mask[0]
            | ex.ring_excl_mask[1]
            | ex.ring_excl_mask[2]
            | ex.ring_excl_mask[3])
            == 0
        {
            return SiftStatus::Ok;
        }
        ek.ring_excl_mask = ex.ring_excl_mask;
        // SAFETY: appends `ek`.
        return unsafe { dir_push(dir_mcxt, keys, nk, ck, 32, ek, err) };
    }
    if ex.years.n > u32::from(u16::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope summary excluded years count exceeds limit",
            "Narrow the timestamp range of excluded rows per scope key.",
        );
    }
    if ex.months.n > u32::from(u16::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope summary excluded months count exceeds limit",
            "Narrow the timestamp range of excluded rows per scope key.",
        );
    }
    // SAFETY: reads write offset.
    ek.all_off = unsafe { sift_f2a_write_len(out) } - base;
    // SAFETY: streams all-time excluded cube.
    ek.all_len = match unsafe { stream_cube(out, &ex.all, opt, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: reads `*ny`.
    ek.year_dir_off = unsafe { *ny };
    ek.nyears = ex.years.n as u16;
    // SAFETY: streams excluded year cells.
    crate::try_status!(unsafe {
        emit_year_table_cells(
            key_ord, &ex.years, out, base, years, ny, cy, 32, dir_mcxt, opt, err,
        )
    });
    // SAFETY: sorts excluded months.
    unsafe { sift_smonth_sort(&ex.months) };
    // SAFETY: reads `*nm`.
    ek.month_dir_off = unsafe { *nm };
    ek.nmonths = ex.months.n as u16;
    for j in 0..ex.months.n {
        // SAFETY: `j < ex.months.n`.
        let me = unsafe { &*ex.months.e.add(j as usize) };
        // SAFETY: streams excluded month cube.
        let (at, clen) = match unsafe { stream_cube_at(out, base, &me.cube, opt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let cell = SiftScopeExclMonthCellC {
            month_id: me.month_id,
            cube_len: clen,
            cube_off: at,
        };
        // SAFETY: appends month cell.
        crate::try_status!(unsafe { dir_push(dir_mcxt, months, nm, cm, 64, cell, err) });
    }
    // SAFETY: packs excluded days.
    crate::try_status!(unsafe {
        pack_day_table(key_ord, &ex.days, out, base, dbs, ndb, cdb, dir_mcxt, err)
    });
    ek.ring_excl_mask = ex.ring_excl_mask;
    // SAFETY: appends `ek`.
    unsafe { dir_push(dir_mcxt, keys, nk, ck, 32, ek, err) }
}

/// FFI entrypoint for `sift_emit_excl`.
///
/// # Safety
/// `out` and `recs` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_excl(
    out: *mut c_void,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads starting offset and current MemoryContext.
    let base = unsafe { sift_f2a_write_len(out) };
    // SAFETY: queries `CurrentMemoryContext`.
    let mcxt = unsafe { sift_host_current_mcxt() };
    let mut keys: *mut SiftScopeExclKeyC = ptr::null_mut();
    let mut years: *mut SiftScopeYearCellC = ptr::null_mut();
    let mut months: *mut SiftScopeExclMonthCellC = ptr::null_mut();
    let mut dbs: *mut SiftScopeDayBlockEntryC = ptr::null_mut();
    let (mut nk, mut ck) = (0u32, 0u32);
    let (mut ny, mut cy) = (0u32, 0u32);
    let (mut nm, mut cm) = (0u32, 0u32);
    let (mut ndb, mut cdb) = (0u32, 0u32);
    let mut st = SiftStatus::Ok;
    for i in 0..nrecs {
        // SAFETY: emits excl key `i`.
        st = unsafe {
            sift_rs_f2a_emit_excl_key(
                i,
                recs.add(i as usize),
                out,
                base,
                &mut keys,
                &mut nk,
                &mut ck,
                &mut years,
                &mut ny,
                &mut cy,
                &mut months,
                &mut nm,
                &mut cm,
                &mut dbs,
                &mut ndb,
                &mut cdb,
                mcxt,
                ptr::null_mut(),
                err,
            )
        };
        if !st.is_ok() {
            break;
        }
    }
    if st.is_ok() {
        let mut ft = SiftScopeExclFooterC {
            nkeys: nk,
            nyears: ny,
            nmonths: nm,
            ndayblocks: ndb,
            ..SiftScopeExclFooterC::default()
        };
        macro_rules! dir_tab {
            ($ptr:expr, $n:expr, $ty:ty, $slot:expr) => {
                (
                    $ptr.cast(),
                    u64::from($n) * (size_of::<$ty>() as u64),
                    $slot,
                )
            };
        }
        let tables: [(*const c_void, u64, &mut u64); 4] = [
            dir_tab!(keys, nk, SiftScopeExclKeyC, &mut ft.keys_off),
            dir_tab!(years, ny, SiftScopeYearCellC, &mut ft.years_off),
            dir_tab!(months, nm, SiftScopeExclMonthCellC, &mut ft.months_off),
            dir_tab!(dbs, ndb, SiftScopeDayBlockEntryC, &mut ft.dayblocks_off),
        ];
        for (data, bytes, off_slot) in tables {
            // SAFETY: pads output and writes directory table.
            st = unsafe { sift_f2a_scope_write_pad(out, err) };
            if !st.is_ok() {
                break;
            }
            // SAFETY: reads write length.
            *off_slot = unsafe { sift_f2a_write_len(out) } - base;
            if bytes > 0 {
                // SAFETY: writes directory bytes.
                st = unsafe { sift_f2a_scope_write(out, data, bytes, err) };
                if !st.is_ok() {
                    break;
                }
            }
        }
        if st.is_ok() {
            // SAFETY: pads and writes excl footer.
            st = unsafe { sift_f2a_scope_write_pad(out, err) };
        }
        if st.is_ok() {
            // SAFETY: writes excl footer.
            st = unsafe { crate::f2a_cube_ffi::write_pod_st(out, &ft, err) };
        }
    }
    // SAFETY: frees temporary directory arrays.
    unsafe {
        pfree(keys.cast::<c_void>());
        pfree(years.cast::<c_void>());
        pfree(months.cast::<c_void>());
        pfree(dbs.cast::<c_void>());
    }
    st
}
