use super::*;
use crate::cube::abi::Record;
use crate::cube::abi::Section;
pub(super) unsafe fn dir_push<T>(
    dir_mcxt: &HostMemCtx,
    arr: *mut *mut T,
    n: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    val: T,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if *n == *cap {
            *arr = dir_grow_huge(dir_mcxt, *arr, &mut *cap, init_cap)?;
        }
        let entries = *arr;
        entries.add(*n as usize).write(val);
        *n += 1;
    }
    Ok(())
}
unsafe fn copy_excl_from_meta(
    m: &crate::cube::abi::SiftScopeMetaC,
    old_ord: u32,
    new_ord: u32,
    out: &mut dyn ScopeOut,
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
    dir_mcxt: &HostMemCtx,
    mut opt: Option<&mut SiftOptWritersC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let excl = m.excl.get();
        let Some(ft) = excl.read_tail::<SiftScopeExclFooterC>()? else {
            return Ok(());
        };
        let slen = excl.len();
        if ft.nkeys == 0 || ft.keys_off > slen || ft.years_off > slen || ft.months_off > slen || ft.dayblocks_off > slen
        {
            return Ok(());
        }
        let ek_sz = size_of::<SiftScopeExclKeyC>() as u64;
        let at_key = first_of_key(excl, ft.keys_off, ft.nkeys, ek_sz, old_ord)?;
        if at_key == ft.nkeys {
            return Ok(());
        }
        let mut ek: SiftScopeExclKeyC = excl.read(ft.keys_off + u64::from(at_key) * ek_sz)?;
        if ek.key_ord != old_ord {
            return Ok(());
        }
        let at = out.len() - base;
        let (y_base, m_base) = (*ny, *nm);
        ek.all_len = copy_or_rebind_cube(out, m, excl, ek.all_off, ek.all_len, opt.as_deref_mut())?;
        ek.all_off = at;
        let mut ctx = ExclCopyCtx { m, excl, out: &mut *out, base, dir_mcxt: dir_mcxt.as_ptr(), opt };
        ctx.copy_cells(
            (ft.years_off, ek.year_dir_off, ek.nyears),
            (years, ny, cy, 32),
            |yc| (yc.cube_off, yc.cube_len),
            |yc, at, len| {
                yc.key_ord = new_ord;
                yc.cube_off = at;
                yc.cube_len = len;
            },
        )?;
        ek.year_dir_off = y_base;
        ctx.copy_cells(
            (ft.months_off, ek.month_dir_off, ek.nmonths),
            (months, nm, cm, 64),
            |mc| (mc.cube_off, mc.cube_len),
            |mc, at, len| {
                mc.cube_off = at;
                mc.cube_len = len;
            },
        )?;
        ek.month_dir_off = m_base;
        ek.key_ord = new_ord;
        copy_dayblock_run(excl, ft.dayblocks_off, ft.ndayblocks, old_ord, new_ord, out, base, dbs, ndb, cdb, dir_mcxt)?;
        dir_push(dir_mcxt, keys, nk, ck, 32, ek)
    }
}
struct ExclCopyCtx<'a> {
    m: &'a crate::cube::abi::SiftScopeMetaC,
    excl: Section<'a>,
    out: &'a mut dyn ScopeOut,
    base: u64,
    dir_mcxt: *mut HostMemCtx,
    opt: Option<&'a mut SiftOptWritersC>,
}
impl ExclCopyCtx<'_> {
    unsafe fn copy_cells<T: Record>(
        &mut self,
        (dir_off, first, count): (u64, u32, u16),
        (cells, n, cap, init_cap): (*mut *mut T, *mut u32, *mut u32, u32),
        mut get_cube: impl FnMut(&T) -> (u64, u32),
        mut set_cube: impl FnMut(&mut T, u64, u32),
    ) -> Result<(), sift_host::SiftError> {
        let sz = size_of::<T>() as u64;
        for j in 0..u32::from(count) {
            let mut cell: T = self.excl.read(dir_off + u64::from(first + j) * sz)?;
            let at = self.out.len() - self.base;
            let (off, len) = get_cube(&cell);
            let new_len =
                unsafe { copy_or_rebind_cube(&mut *self.out, self.m, self.excl, off, len, self.opt.as_deref_mut()) }?;
            set_cube(&mut cell, at, new_len);
            unsafe { dir_push(sift_pg_base::pg::context(self.dir_mcxt), cells, &mut *n, &mut *cap, init_cap, cell) }?;
        }
        Ok(())
    }
}
pub(super) unsafe fn emit_year_table_cells(
    key_ord: u32,
    yt: &crate::f2::cube::abi::SiftScopeYearTableC,
    out: &mut dyn ScopeOut,
    base: u64,
    cells: &mut *mut SiftScopeYearCellC,
    nc: &mut u32,
    cap: &mut u32,
    init_cap: u32,
    dir_mcxt: &HostMemCtx,
    mut opt: Option<&mut SiftOptWritersC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        for ye in sift_pg_base::guard::opt_slice(yt.e, yt.n.max(0) as usize) {
            let (at, clen) = stream_cube_at(&mut *out, base, &ye.cube, opt.as_deref_mut())?;
            let cell = SiftScopeYearCellC { key_ord, year: ye.year, cube_off: at, cube_len: clen, pad: 0 };
            dir_push(dir_mcxt, cells, &mut *nc, &mut *cap, init_cap, cell)?;
        }
        Ok(())
    }
}
unsafe fn stream_cube_at(
    out: &mut dyn ScopeOut,
    base: u64,
    cube: &SiftScopeCubeAccC,
    opt: Option<&mut SiftOptWritersC>,
) -> Result<(u64, u32), sift_host::SiftError> {
    unsafe {
        let at = out.len() - base;
        let clen = stream_cube(out, cube, opt)?;
        Ok((at, clen))
    }
}
pub unsafe fn sift_rs_f2a_emit_excl_key(
    key_ord: u32,
    r: &SiftKeyRecC,
    out: &mut dyn ScopeOut,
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
    dir_mcxt: &HostMemCtx,
    mut opt: Option<&mut SiftOptWritersC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rr = &*r;
        if rr.excl.is_null() && !rr.from.is_null() {
            return copy_excl_from_meta(
                &*rr.from,
                rr.from_ord,
                key_ord,
                &mut *out,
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
            );
        }
        if rr.excl.is_null() {
            return Ok(());
        }
        let ex = &mut *rr.excl;
        if ex.all.row_count == 0 {
            return Ok(());
        }
        let mut ek = SiftScopeExclKeyC { key_ord, ..SiftScopeExclKeyC::default() };
        if (rr.root.flags & SIFT_L2_PART_LOCAL) != 0 {
            if (ex.ring_excl_mask[0] | ex.ring_excl_mask[1] | ex.ring_excl_mask[2] | ex.ring_excl_mask[3]) == 0 {
                return Ok(());
            }
            ek.ring_excl_mask = ex.ring_excl_mask;
            return dir_push(dir_mcxt, keys, nk, ck, 32, ek);
        }
        if ex.years.n > u32::from(u16::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope summary excluded years count exceeds limit",
                "Narrow the timestamp range of excluded rows per scope key.",
            ));
        }
        if ex.months.n > u32::from(u16::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope summary excluded months count exceeds limit",
                "Narrow the timestamp range of excluded rows per scope key.",
            ));
        }
        ek.all_off = out.len() - base;
        ek.all_len = stream_cube(&mut *out, &ex.all, opt.as_deref_mut())?;
        ek.year_dir_off = *ny;
        ek.nyears = ex.years.n as u16;
        emit_year_table_cells(key_ord, &ex.years, out, base, years, ny, cy, 32, dir_mcxt, opt.as_deref_mut())?;
        sift_smonth_sort(&mut ex.months);
        ek.month_dir_off = *nm;
        ek.nmonths = ex.months.n as u16;
        for me in sift_pg_base::guard::opt_slice(ex.months.e, ex.months.n.max(0) as usize) {
            let (at, clen) = stream_cube_at(&mut *out, base, &me.cube, opt.as_deref_mut())?;
            let cell = SiftScopeExclMonthCellC { month_id: me.month_id, cube_len: clen, cube_off: at };
            dir_push(dir_mcxt, months, nm, cm, 64, cell)?;
        }
        pack_day_table(key_ord, Some(&mut ex.days), out, base, dbs, ndb, cdb, dir_mcxt)?;
        ek.ring_excl_mask = ex.ring_excl_mask;
        dir_push(dir_mcxt, keys, nk, ck, 32, ek)
    }
}
fn put_dir<T: Record>(
    out: &mut dyn ScopeOut,
    base: u64,
    entries: &[T],
    off: &mut u64,
) -> Result<(), sift_host::SiftError> {
    out.pad()?;
    *off = out.len() - base;
    out.put_all(entries)
}
pub(crate) unsafe fn sift_rs_f2a_emit_excl(
    out: &mut dyn ScopeOut,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let base = out.len();
        let mcxt = sift_host_current_mcxt();
        let (mut keys, mut years) = (ptr::null_mut(), ptr::null_mut());
        let (mut months, mut dbs) = (ptr::null_mut(), ptr::null_mut());
        let (mut nk, mut ck) = (0u32, 0u32);
        let (mut ny, mut cy) = (0u32, 0u32);
        let (mut nm, mut cm) = (0u32, 0u32);
        let (mut ndb, mut cdb) = (0u32, 0u32);
        let mut res: Result<(), sift_host::SiftError> = Ok(());
        for i in 0..nrecs {
            res = sift_rs_f2a_emit_excl_key(
                i,
                &*recs.add(i as usize),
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
                sift_pg_base::pg::context(mcxt),
                None,
            );
            if res.is_err() {
                break;
            }
        }
        if res.is_ok() {
            let mut ft = SiftScopeExclFooterC {
                nkeys: nk,
                nyears: ny,
                nmonths: nm,
                ndayblocks: ndb,
                ..SiftScopeExclFooterC::default()
            };
            res = (|| {
                put_dir(out, base, sift_pg_base::guard::opt_slice(keys, nk as usize), &mut ft.keys_off)?;
                put_dir(out, base, sift_pg_base::guard::opt_slice(years, ny as usize), &mut ft.years_off)?;
                put_dir(out, base, sift_pg_base::guard::opt_slice(months, nm as usize), &mut ft.months_off)?;
                put_dir(out, base, sift_pg_base::guard::opt_slice(dbs, ndb as usize), &mut ft.dayblocks_off)?;
                out.pad()?;
                out.put(&ft)
            })();
        }
        pfree(keys);
        pfree(years);
        pfree(months);
        pfree(dbs);
        res
    }
}
