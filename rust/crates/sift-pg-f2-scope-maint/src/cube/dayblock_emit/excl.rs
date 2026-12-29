use super::*;
pub(super) unsafe fn dir_push<T>(
    dir_mcxt: *mut HostMemCtx,
    arr: *mut *mut T,
    n: *mut u32,
    cap: *mut u32,
    init_cap: u32,
    val: T,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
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
    })
}
unsafe fn copy_excl_from_meta(
    m: *const crate::cube::abi::SiftScopeMetaC,
    old_ord: u32,
    new_ord: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    keys: &mut *mut SiftScopeExclKeyC,
    nk: &mut u32,
    ck: &mut u32,
    years: *mut *mut SiftScopeYearCellC,
    ny: *mut u32,
    cy: *mut u32,
    months: *mut *mut SiftScopeExclMonthCellC,
    nm: *mut u32,
    cm: *mut u32,
    dbs: &mut *mut SiftScopeDayBlockEntryC,
    ndb: &mut u32,
    cdb: &mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mut l2_year, mut dayblocks, mut excl) = (ptr::null(), ptr::null(), ptr::null());
        sift_f2a_meta_dayblock_emit_secs(m, &mut l2_year, &mut dayblocks, &mut excl);
        let Some((slen, ft)) =
            (match crate::f2::cube::read_sec_tail_pod::<SiftScopeExclFooterC>(excl, err) {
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
        let at_key = sift_pg_base::try_status!(
            value,
            first_of_key(excl, ft.keys_off, ft.nkeys, ek_sz, old_ord, err)
        );
        if at_key == ft.nkeys {
            return SiftStatus::Ok;
        }
        let mut ek: SiftScopeExclKeyC =
            match crate::f2::cube::read_pod(excl, ft.keys_off + u64::from(at_key) * ek_sz, err) {
                Ok(v) => v,
                Err(st) => return st,
            };
        if ek.key_ord != old_ord {
            return SiftStatus::Ok;
        }
        let at = sift_f2a_write_len(out) - base;
        let (y_base, m_base) = (*ny, *nm);
        ek.all_len = match copy_or_rebind_cube(out, m, excl, ek.all_off, ek.all_len, opt, err) {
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
        let st = ctx.copy_cells(
            (ft.years_off, ek.year_dir_off, ek.nyears),
            (years, ny, cy, 32),
            |yc| (yc.cube_off, yc.cube_len),
            |yc, at, len| {
                yc.key_ord = new_ord;
                yc.cube_off = at;
                yc.cube_len = len;
            },
        );
        crate::try_status!(st);
        ek.year_dir_off = y_base;
        let st = ctx.copy_cells(
            (ft.months_off, ek.month_dir_off, ek.nmonths),
            (months, nm, cm, 64),
            |mc| (mc.cube_off, mc.cube_len),
            |mc, at, len| {
                mc.cube_off = at;
                mc.cube_len = len;
            },
        );
        crate::try_status!(st);
        ek.month_dir_off = m_base;
        ek.key_ord = new_ord;
        crate::try_status!(crate::status_of(
            err,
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
                dir_mcxt
            )
        ));
        crate::status_of(err, dir_push(dir_mcxt, keys, nk, ck, 32, ek))
    })
}
struct ExclCopyCtx {
    m: *const crate::cube::abi::SiftScopeMetaC,
    excl: *const crate::cube::abi::SiftScopeSectionC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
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
            let mut cell: T = match unsafe {
                crate::f2::cube::read_pod(self.excl, dir_off + u64::from(first + j) * sz, self.err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            let at = unsafe { sift_f2a_write_len(self.out) } - self.base;
            let (off, len) = get_cube(&cell);
            let new_len = match unsafe {
                copy_or_rebind_cube(self.out, self.m, self.excl, off, len, self.opt, self.err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            set_cube(&mut cell, at, new_len);
            crate::try_status!(unsafe {
                crate::status_of(
                    self.err,
                    dir_push(self.dir_mcxt, cells, n, cap, init_cap, cell),
                )
            });
        }
        SiftStatus::Ok
    }
}
pub(super) unsafe fn emit_year_table_cells(
    key_ord: u32,
    yt: &crate::f2::cube::abi::SiftScopeYearTableC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    cells: *mut *mut SiftScopeYearCellC,
    nc: *mut u32,
    cap: *mut u32,
    init_cap: u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        for ye in sift_pg_base::guard::opt_slice(yt.e, yt.n.max(0) as usize) {
            let (at, clen) =
                sift_pg_base::try_status!(value, stream_cube_at(out, base, &ye.cube, opt, err));
            let cell = SiftScopeYearCellC {
                key_ord,
                year: ye.year,
                cube_off: at,
                cube_len: clen,
                pad: 0,
            };
            crate::try_status!(crate::status_of(
                err,
                dir_push(dir_mcxt, cells, nc, cap, init_cap, cell)
            ));
        }
        SiftStatus::Ok
    })
}
unsafe fn stream_cube_at(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    cube: &SiftScopeCubeAccC,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> Result<(u64, u32), SiftStatus> {
    unsafe {
        let at = sift_f2a_write_len(out) - base;
        let clen = stream_cube(out, cube, opt, err)?;
        Ok((at, clen))
    }
}
pub unsafe fn sift_rs_f2a_emit_excl_key(
    key_ord: u32,
    r: *const SiftKeyRecC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    base: u64,
    keys: &mut *mut SiftScopeExclKeyC,
    nk: &mut u32,
    ck: &mut u32,
    years: &mut *mut SiftScopeYearCellC,
    ny: &mut u32,
    cy: &mut u32,
    months: &mut *mut SiftScopeExclMonthCellC,
    nm: &mut u32,
    cm: &mut u32,
    dbs: &mut *mut SiftScopeDayBlockEntryC,
    ndb: &mut u32,
    cdb: &mut u32,
    dir_mcxt: *mut HostMemCtx,
    opt: *mut SiftOptWritersC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let rr = &*r;
        if rr.excl.is_null() && !rr.from.is_null() {
            return crate::status_of(
                err,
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
                ),
            );
        }
        if rr.excl.is_null() {
            return SiftStatus::Ok;
        }
        let ex = &*rr.excl;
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
            return crate::status_of(err, dir_push(dir_mcxt, keys, nk, ck, 32, ek));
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
        ek.all_off = sift_f2a_write_len(out) - base;
        ek.all_len = match stream_cube(out, &ex.all, opt, err) {
            Ok(v) => v,
            Err(st) => return st,
        };
        ek.year_dir_off = *ny;
        ek.nyears = ex.years.n as u16;
        crate::try_status!(crate::status_of(
            err,
            emit_year_table_cells(
                key_ord, &ex.years, out, base, years, ny, cy, 32, dir_mcxt, opt
            )
        ));
        sift_smonth_sort(&ex.months);
        ek.month_dir_off = *nm;
        ek.nmonths = ex.months.n as u16;
        for me in sift_pg_base::guard::opt_slice(ex.months.e, ex.months.n.max(0) as usize) {
            let (at, clen) =
                sift_pg_base::try_status!(value, stream_cube_at(out, base, &me.cube, opt, err));
            let cell = SiftScopeExclMonthCellC {
                month_id: me.month_id,
                cube_len: clen,
                cube_off: at,
            };
            crate::try_status!(crate::status_of(
                err,
                dir_push(dir_mcxt, months, nm, cm, 64, cell)
            ));
        }
        crate::try_status!(crate::status_of(
            err,
            pack_day_table(key_ord, &ex.days, out, base, dbs, ndb, cdb, dir_mcxt)
        ));
        ek.ring_excl_mask = ex.ring_excl_mask;
        crate::status_of(err, dir_push(dir_mcxt, keys, nk, ck, 32, ek))
    })
}
pub unsafe extern "C" fn sift_rs_f2a_emit_excl(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let base = sift_f2a_write_len(out);
        let mcxt = sift_host_current_mcxt();
        let (mut keys, mut years) = (ptr::null_mut(), ptr::null_mut());
        let (mut months, mut dbs) = (ptr::null_mut(), ptr::null_mut());
        let (mut nk, mut ck) = (0u32, 0u32);
        let (mut ny, mut cy) = (0u32, 0u32);
        let (mut nm, mut cm) = (0u32, 0u32);
        let (mut ndb, mut cdb) = (0u32, 0u32);
        let mut st = SiftStatus::Ok;
        for i in 0..nrecs {
            st = crate::status_of(
                err,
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
                ),
            );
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
            let tables: [(*const u8, u64, &mut u64); 4] = [
                dir_tab!(keys, nk, SiftScopeExclKeyC, &mut ft.keys_off),
                dir_tab!(years, ny, SiftScopeYearCellC, &mut ft.years_off),
                dir_tab!(months, nm, SiftScopeExclMonthCellC, &mut ft.months_off),
                dir_tab!(dbs, ndb, SiftScopeDayBlockEntryC, &mut ft.dayblocks_off),
            ];
            for (data, bytes, off_slot) in tables {
                st = crate::status_of(err, sift_f2a_scope_write_pad(out));
                if !st.is_ok() {
                    break;
                }
                *off_slot = sift_f2a_write_len(out) - base;
                if bytes > 0 {
                    st = crate::status_of(err, sift_f2a_scope_write(out, data.cast(), bytes));
                    if !st.is_ok() {
                        break;
                    }
                }
            }
            if st.is_ok() {
                st = crate::status_of(err, sift_f2a_scope_write_pad(out));
            }
            if st.is_ok() {
                st = crate::status_of(err, crate::f2::cube::write_pod_st(out, &ft));
            }
        }
        pfree(keys);
        pfree(years);
        pfree(months);
        pfree(dbs);
        st
    }
}
