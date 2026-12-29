use crate::f2::cube::abi::{
    SIFT_GRANULE_ROWS, SIFT_SCOPE_ABSORBED_DELTAS_MAGIC, SIFT_SCOPE_ABSORBED_MAGIC,
    SiftKeepPartFnC, SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeAbsorbedDeltaC,
    SiftScopeAbsorbedDeltasHdrC, SiftScopeAbsorbedEntC, SiftScopeAbsorbedHdrC, sift_f2a_bytes_read,
    sift_f2a_call_keep_part, sift_f2a_phase_visit_row_delta, sift_f2a_scope_write,
    sift_f2a_scope_write_pad, sift_f2a_section_len,
};
use crate::f2::cube::{align8_u64, palloc, repalloc_or_alloc, set_err};
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::absorbed_alg::{
    AbsorbedCellLike, AbsorbedDeltaLike, AbsorbedEntLike, absorbed_cells_digest,
    absorbed_granule_cell_range, absorbed_span_rows, delta_lower_bound, ent_cmp, ent_lower_bound,
    merge_sorted_u16_rows, validate_absorbed_deltas, validate_absorbed_rows,
};
impl AbsorbedEntLike for SiftScopeAbsorbedEntC {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn count(&self) -> u32 {
        self.n
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
}
impl AbsorbedDeltaLike for SiftScopeAbsorbedDeltaC {
    #[inline]
    fn part_gen(&self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn digest(&self) -> u64 {
        self.digest
    }
    #[inline]
    fn off(&self) -> u64 {
        self.off
    }
    #[inline]
    fn count(&self) -> u64 {
        self.n
    }
}
impl AbsorbedCellLike for SiftScopeAbsorbedCellC {
    #[inline]
    fn granule(&self) -> u32 {
        self.granule
    }
    #[inline]
    fn row(&self) -> u16 {
        self.row
    }
    #[inline]
    fn attnum(&self) -> i16 {
        self.attnum
    }
    #[inline]
    fn flags(&self) -> u8 {
        self.flags
    }
    #[inline]
    fn val(&self) -> i64 {
        self.val
    }
}
use crate::guard::opt_slice;
unsafe fn alloc_read_pair<A, B>(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    (n_a, n_b): (u64, u64),
    (out_a, out_b): (&mut *mut A, &mut *mut B),
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let a_bytes = n_a * (size_of::<A>() as u64);
        let b_bytes = n_b * (size_of::<B>() as u64);
        unsafe {
            *out_a = palloc((n_a.max(1) as usize) * size_of::<A>(), false).cast::<A>();
            *out_b = palloc((n_b.max(1) as usize) * size_of::<B>(), false).cast::<B>();
            if a_bytes > 0 {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_bytes_read(sec, off, a_bytes, (*out_a).cast())
                ));
            }
            if b_bytes > 0 {
                return crate::status_of(
                    err,
                    sift_f2a_bytes_read(sec, off + a_bytes, b_bytes, (*out_b).cast()),
                );
            }
        }
        SiftStatus::Ok
    })
}
unsafe fn read_and_validate_pair<A, B>(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    off: u64,
    counts: (u64, u64),
    outs: (&mut *mut A, &mut *mut B),
    err: &mut SiftErrBuf,
    validate: impl FnOnce(&[A], &[B]) -> Result<(), &'static str>,
) -> SiftStatus {
    let (sl_a, sl_b) = unsafe {
        crate::try_status!(crate::status_of(
            err,
            alloc_read_pair(sec, off, counts, (&mut *outs.0, &mut *outs.1))
        ));
        (
            opt_slice(*outs.0, counts.0 as usize),
            opt_slice(*outs.1, counts.1 as usize),
        )
    };
    if let Err(msg) = validate(sl_a, sl_b) {
        return set_err(err, SiftStatus::ErrCorruptIndex, msg);
    }
    SiftStatus::Ok
}
unsafe fn write_hdr_and_pair<H, A, B>(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    hdr: &H,
    a: *const A,
    n_a: u64,
    b: *const B,
    n_b: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::write_pod_st(out, hdr)?;
        sift_f2a_scope_write(out, a.cast(), n_a * (size_of::<A>() as u64))?;
        sift_f2a_scope_write(out, b.cast(), n_b * (size_of::<B>() as u64))
    }
}
unsafe fn read_deltas(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    slen: u64,
    at: u64,
    out: &mut SiftScopeAbsorbedC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut h = SiftScopeAbsorbedDeltasHdrC::default();
        let hdr_sz = size_of::<SiftScopeAbsorbedDeltasHdrC>() as u64;
        let parts_at = at + hdr_sz;
        sift_f2a_phase_visit_row_delta(15);
        if slen >= parts_at {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(sec, at, hdr_sz, ptr::from_mut(&mut h).cast())
            ));
        }
        let delta_bytes = u64::from(h.nparts) * (size_of::<SiftScopeAbsorbedDeltaC>() as u64);
        let cell_bytes = h
            .ncells
            .saturating_mul(size_of::<SiftScopeAbsorbedCellC>() as u64);
        if h.magic != SIFT_SCOPE_ABSORBED_DELTAS_MAGIC
            || h.seen == 0
            || h.ncells > slen
            || slen
                != parts_at
                    .saturating_add(delta_bytes)
                    .saturating_add(cell_bytes)
        {
            return set_err(
                err,
                SiftStatus::ErrCorruptIndex,
                "corrupt scope object: absorbed column deltas section",
            );
        }
        out.seen = h.seen;
        out.ndeltas = h.nparts;
        out.ncells = h.ncells;
        read_and_validate_pair(
            sec,
            parts_at,
            (u64::from(h.nparts), h.ncells),
            (&mut out.deltas, &mut out.cells),
            err,
            |deltas_sl, cells_sl| {
                validate_absorbed_deltas(deltas_sl, cells_sl, || {
                    sift_f2a_phase_visit_row_delta(14);
                })
            },
        )
    }
}
unsafe fn compact_kept<E: Copy, V>(
    entries: *mut E,
    nentries: u32,
    vals: *mut V,
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
    get_meta: fn(&E) -> (u64, u64, u64),
    set_off: fn(&mut E, u64),
) -> Result<(u32, u64), SiftStatus> {
    let (mut w, mut vw) = (0u32, 0u64);
    unsafe {
        for i in 0..nentries {
            let mut e = *entries.add(i as usize);
            let (part_gen, off, len) = get_meta(&e);
            let mut ok = false;
            crate::check_status(crate::status_of(
                err,
                sift_f2a_call_keep_part(keep, arg, part_gen, &mut ok),
            ))?;
            if !ok {
                continue;
            }
            if len > 0 && vw != off {
                ptr::copy(vals.add(off as usize), vals.add(vw as usize), len as usize);
            }
            set_off(&mut e, vw);
            vw += len;
            *entries.add(w as usize) = e;
            w += 1;
        }
    }
    Ok((w, vw))
}
unsafe fn insert_entry_slot<E>(arr: &mut *mut E, n: &mut u32, at: u32, val: E) {
    let new_n = (*n + 1) as usize;
    unsafe {
        *arr = repalloc_or_alloc((*arr).cast(), new_n * size_of::<E>()).cast::<E>();
        let move_n = (*n - at) as usize;
        if move_n > 0 {
            ptr::copy((*arr).add(at as usize), (*arr).add(at as usize + 1), move_n);
        }
        *(*arr).add(at as usize) = val;
        *n += 1;
    }
}
pub unsafe fn sift_rs_f2a_scope_absorbed_read(
    sec: *const crate::cube::abi::SiftScopeSectionC,
    out: *mut SiftScopeAbsorbedC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut h = SiftScopeAbsorbedHdrC::default();
        let hdr_sz = size_of::<SiftScopeAbsorbedHdrC>() as u64;
        let (or, slen) = {
            sift_f2a_phase_visit_row_delta(18);
            ptr::write_bytes(out, 0, 1);
            let or = &mut *out;
            let slen = sift_f2a_section_len(sec);
            if slen == 0 {
                return SiftStatus::Ok;
            }
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(sec, 0, slen.min(hdr_sz), ptr::from_mut(&mut h).cast())
            ));
            (or, slen)
        };
        let ent_bytes = u64::from(h.nentries) * (size_of::<SiftScopeAbsorbedEntC>() as u64);
        let row_bytes = h.nrows.saturating_mul(size_of::<u16>() as u64);
        let body = hdr_sz.saturating_add(ent_bytes).saturating_add(row_bytes);
        let deltas_hdr_sz = size_of::<SiftScopeAbsorbedDeltasHdrC>() as u64;
        if slen < hdr_sz
            || h.magic != SIFT_SCOPE_ABSORBED_MAGIC
            || h.nrows < u64::from(h.nentries)
            || h.nrows > u64::from(h.nentries) * (SIFT_GRANULE_ROWS as u64)
            || slen < body
            || (h.nentries == 0 && slen < align8_u64(body) + deltas_hdr_sz)
        {
            return set_err(
                err,
                SiftStatus::ErrCorruptIndex,
                "corrupt scope object: absorbed rows section",
            );
        }
        if slen >= align8_u64(body) + 8 {
            crate::try_status!(read_deltas(sec, slen, align8_u64(body), or, err));
        }
        or.nentries = h.nentries;
        or.nrows = h.nrows;
        read_and_validate_pair(
            sec,
            hdr_sz,
            (u64::from(h.nentries), h.nrows),
            (&mut or.ent, &mut or.rows),
            err,
            validate_absorbed_rows,
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_absorbed_write(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    a: *const SiftScopeAbsorbedC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let ar = &*a;
        let h = SiftScopeAbsorbedHdrC {
            magic: SIFT_SCOPE_ABSORBED_MAGIC,
            nentries: ar.nentries,
            nrows: ar.nrows,
        };
        crate::try_status!(crate::status_of(
            err,
            write_hdr_and_pair(out, &h, ar.ent, u64::from(ar.nentries), ar.rows, ar.nrows)
        ));
        let st = crate::status_of(err, sift_f2a_scope_write_pad(out));
        if !st.is_ok() || ar.seen == 0 {
            return st;
        }
        let dh = SiftScopeAbsorbedDeltasHdrC {
            magic: SIFT_SCOPE_ABSORBED_DELTAS_MAGIC,
            nparts: ar.ndeltas,
            seen: ar.seen,
            ncells: ar.ncells,
        };
        crate::status_of(
            err,
            write_hdr_and_pair(
                out,
                &dh,
                ar.deltas,
                u64::from(ar.ndeltas),
                ar.cells,
                ar.ncells,
            ),
        )
    })
}
pub(crate) unsafe fn sift_scope_absorbed_rows(
    a: *const SiftScopeAbsorbedC,
    part_gen: u64,
    granule: u32,
    n_out: &mut u32,
) -> *const u16 {
    unsafe {
        *n_out = 0;
        if a.is_null() {
            return ptr::null();
        }
        sift_f2a_phase_visit_row_delta(19);
        let ar = &*a;
        let entries = opt_slice(ar.ent, ar.nentries as usize);
        let i = ent_lower_bound(entries, part_gen, granule);
        if i >= entries.len() || ent_cmp(part_gen, granule, &entries[i]) != Ordering::Equal {
            return ptr::null();
        }
        *n_out = entries[i].n;
        ar.rows.add(entries[i].off as usize)
    }
}
pub(crate) unsafe fn sift_scope_absorbed_span_rows(
    a: *const SiftScopeAbsorbedC,
    part_gen: u64,
    first: u32,
    count: u32,
) -> u64 {
    unsafe {
        sift_f2a_phase_visit_row_delta(20);
        if a.is_null() {
            return 0;
        }
        sift_f2a_phase_visit_row_delta(19);
        let ar = &*a;
        absorbed_span_rows(
            opt_slice(ar.ent, ar.nentries as usize),
            part_gen,
            first,
            count,
        )
    }
}
pub(crate) unsafe fn sift_scope_absorbed_add(
    a: *mut SiftScopeAbsorbedC,
    part_gen: u64,
    granule: u32,
    rows: *const u16,
    n: u32,
) {
    if a.is_null() {
        return;
    }
    unsafe {
        sift_f2a_phase_visit_row_delta(11);
        if n == 0 {
            return;
        }
        sift_f2a_phase_visit_row_delta(19);
        let ar = &mut *a;
        let entries = opt_slice(ar.ent, ar.nentries as usize);
        let i = ent_lower_bound(entries, part_gen, granule);
        let have = i < entries.len() && ent_cmp(part_gen, granule, &entries[i]) == Ordering::Equal;
        let (had, at) = if have {
            (entries[i].n, entries[i].off)
        } else if i < entries.len() {
            (0, entries[i].off)
        } else {
            (0, ar.nrows)
        };
        let old_rows = opt_slice(ar.rows.add(at as usize), had as usize);
        let add_rows = opt_slice(rows, n as usize);
        let merged = merge_sorted_u16_rows(old_rows, add_rows);
        let new_nrows = ar.nrows + u64::from(n);
        ar.rows = repalloc_or_alloc(ar.rows.cast(), (new_nrows as usize) * size_of::<u16>())
            .cast::<u16>();
        let tail = (ar.nrows - at - u64::from(had)) as usize;
        if tail > 0 {
            ptr::copy(
                ar.rows.add(at as usize + had as usize),
                ar.rows.add(at as usize + had as usize + n as usize),
                tail,
            );
        }
        sift_pg_base::guard::write_slice(ar.rows.add(at as usize), merged.as_ref());
        ar.nrows = new_nrows;
        if !have {
            insert_entry_slot(
                &mut ar.ent,
                &mut ar.nentries,
                i as u32,
                SiftScopeAbsorbedEntC {
                    part_gen,
                    granule,
                    n: 0,
                    off: at,
                },
            );
        }
        let ent_mut = slice::from_raw_parts_mut(ar.ent, ar.nentries as usize);
        ent_mut[i].n += n;
        for e in &mut ent_mut[(i + 1)..] {
            e.off += u64::from(n);
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_absorbed_keep(
    a: *mut SiftScopeAbsorbedC,
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            sift_f2a_phase_visit_row_delta(12);
            let ar = &mut *a;
            let (w, rw) = match compact_kept(
                ar.ent,
                ar.nentries,
                ar.rows,
                keep,
                arg,
                err,
                |e| (e.part_gen, e.off, u64::from(e.n)),
                |e, off| e.off = off,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            ar.nentries = w;
            ar.nrows = rw;
            let (dw, cw) = match compact_kept(
                ar.deltas,
                ar.ndeltas,
                ar.cells,
                keep,
                arg,
                err,
                |d| (d.part_gen, d.off, d.n),
                |d, off| d.off = off,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            ar.ndeltas = dw;
            ar.ncells = cw;
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_scope_absorbed_delta(
    a: *const SiftScopeAbsorbedC,
    part_gen: u64,
) -> *const SiftScopeAbsorbedDeltaC {
    if a.is_null() {
        return ptr::null();
    }
    unsafe {
        sift_f2a_phase_visit_row_delta(16);
        let ar = &*a;
        let deltas = opt_slice(ar.deltas, ar.ndeltas as usize);
        let i = delta_lower_bound(deltas, part_gen);
        if i < deltas.len() && deltas[i].part_gen == part_gen {
            ar.deltas.add(i)
        } else {
            ptr::null()
        }
    }
}
pub(crate) unsafe fn sift_scope_absorbed_set_cells(
    a: *mut SiftScopeAbsorbedC,
    part_gen: u64,
    cells: *const SiftScopeAbsorbedCellC,
    n: u64,
) {
    if a.is_null() {
        return;
    }
    unsafe {
        sift_f2a_phase_visit_row_delta(13);
        sift_f2a_phase_visit_row_delta(16);
        let ar = &mut *a;
        let deltas = opt_slice(ar.deltas, ar.ndeltas as usize);
        let i = delta_lower_bound(deltas, part_gen);
        let have = i < deltas.len() && deltas[i].part_gen == part_gen;
        let (had, at) = if have {
            (deltas[i].n, deltas[i].off)
        } else if i < deltas.len() {
            (0, deltas[i].off)
        } else {
            (0, ar.ncells)
        };
        let digest = absorbed_cells_digest(opt_slice(cells, n as usize));
        if n > had {
            let new_cap = (ar.ncells + n - had) as usize;
            ar.cells = repalloc_or_alloc(
                ar.cells.cast(),
                new_cap * size_of::<SiftScopeAbsorbedCellC>(),
            )
            .cast::<SiftScopeAbsorbedCellC>();
        }
        let tail = (ar.ncells - at - had) as usize;
        if tail > 0 && n != had {
            ptr::copy(
                ar.cells.add((at + had) as usize),
                ar.cells.add((at + n) as usize),
                tail,
            );
        }
        if n > 0 {
            ptr::copy_nonoverlapping(cells, ar.cells.add(at as usize), n as usize);
        }
        ar.ncells = ar.ncells - had + n;
        if have && n == 0 {
            ar.ndeltas -= 1;
            let move_n = (ar.ndeltas as usize) - i;
            if move_n > 0 {
                ptr::copy(ar.deltas.add(i + 1), ar.deltas.add(i), move_n);
            }
        } else if !have && n > 0 {
            insert_entry_slot(
                &mut ar.deltas,
                &mut ar.ndeltas,
                i as u32,
                SiftScopeAbsorbedDeltaC {
                    part_gen,
                    digest,
                    off: at,
                    n,
                },
            );
        }
        let deltas_mut = if ar.ndeltas == 0 {
            &mut [][..]
        } else {
            slice::from_raw_parts_mut(ar.deltas, ar.ndeltas as usize)
        };
        if n > 0 {
            deltas_mut[i] = SiftScopeAbsorbedDeltaC {
                part_gen,
                digest,
                off: at,
                n,
            };
        }
        let start_k = i + usize::from(n > 0);
        for d in &mut deltas_mut[start_k..] {
            d.off = d.off - had + n;
        }
    }
}
pub(crate) unsafe fn sift_scope_absorbed_cells(
    a: *const SiftScopeAbsorbedC,
    part_gen: u64,
    granule: u32,
    n_out: &mut u32,
) -> *const SiftScopeAbsorbedCellC {
    unsafe {
        sift_f2a_phase_visit_row_delta(17);
        *n_out = 0;
        let d_ptr = sift_scope_absorbed_delta(a, part_gen);
        if d_ptr.is_null() {
            return ptr::null();
        }
        let (ar, d) = (&*a, &*d_ptr);
        let part_cells = opt_slice(ar.cells.add(d.off as usize), d.n as usize);
        let (lo, end) = absorbed_granule_cell_range(part_cells, granule);
        *n_out = (end - lo) as u32;
        ar.cells.add((d.off as usize) + lo)
    }
}
