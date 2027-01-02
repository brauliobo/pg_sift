use crate::cube::abi::Record;
use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    SIFT_GRANULE_ROWS, SIFT_SCOPE_ABSORBED_DELTAS_MAGIC, SIFT_SCOPE_ABSORBED_MAGIC, SiftKeepPartFnC,
    SiftScopeAbsorbedC, SiftScopeAbsorbedCellC, SiftScopeAbsorbedDeltaC, SiftScopeAbsorbedDeltasHdrC,
    SiftScopeAbsorbedEntC, SiftScopeAbsorbedHdrC, sift_f2a_call_keep_part, sift_f2a_phase_visit_row_delta,
};
use crate::f2::cube::{align8_u64, palloc};
use crate::guard::opt_slice;
use core::cmp::Ordering;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_f2_cube::absorbed_alg::{
    absorbed_cells_digest, absorbed_granule_cell_range, absorbed_span_rows, delta_lower_bound, ent_cmp,
    ent_lower_bound, merge_sorted_u16_rows, validate_absorbed_deltas, validate_absorbed_rows,
};
fn alloc_read_pair<A: Record, B: Record>(
    sec: Section<'_>,
    off: u64,
    (n_a, n_b): (u64, u64),
    (out_a, out_b): (&mut *mut A, &mut *mut B),
) -> Result<(), sift_host::SiftError> {
    let a_bytes = n_a * (size_of::<A>() as u64);
    let b_bytes = n_b * (size_of::<B>() as u64);
    unsafe {
        *out_a = palloc((n_a.max(1) as usize) * size_of::<A>(), false).cast::<A>();
        *out_b = palloc((n_b.max(1) as usize) * size_of::<B>(), false).cast::<B>();
        if a_bytes > 0 {
            sec.read_slice(off, sift_pg_base::guard::opt_slice_mut(*out_a, n_a as usize))?;
        }
        if b_bytes > 0 {
            return sec.read_slice(off + a_bytes, sift_pg_base::guard::opt_slice_mut(*out_b, n_b as usize));
        }
    }
    Ok(())
}
fn read_and_validate_pair<A: Record, B: Record>(
    sec: Section<'_>,
    off: u64,
    counts: (u64, u64),
    outs: (&mut *mut A, &mut *mut B),
    validate: impl FnOnce(&[A], &[B]) -> Result<(), &'static str>,
) -> Result<(), sift_host::SiftError> {
    let (sl_a, sl_b) = unsafe {
        alloc_read_pair(sec, off, counts, (&mut *outs.0, &mut *outs.1))?;
        (opt_slice(*outs.0, counts.0 as usize), opt_slice(*outs.1, counts.1 as usize))
    };
    if let Err(msg) = validate(sl_a, sl_b) {
        return Err(crate::err_of(SiftStatus::ErrCorruptIndex, msg));
    }
    Ok(())
}
fn write_hdr_and_pair<H: Record, A: Record, B: Record>(
    out: &mut dyn ScopeOut,
    hdr: &H,
    a: &[A],
    b: &[B],
) -> Result<(), sift_host::SiftError> {
    out.put(hdr)?;
    out.put_all(a)?;
    out.put_all(b)
}
fn read_deltas(sec: Section<'_>, slen: u64, at: u64, out: &mut SiftScopeAbsorbedC) -> Result<(), sift_host::SiftError> {
    let mut h = SiftScopeAbsorbedDeltasHdrC::default();
    let hdr_sz = size_of::<SiftScopeAbsorbedDeltasHdrC>() as u64;
    let parts_at = at + hdr_sz;
    sift_f2a_phase_visit_row_delta(15);
    if slen >= parts_at {
        h = sec.read(at)?;
    }
    let delta_bytes = u64::from(h.nparts) * (size_of::<SiftScopeAbsorbedDeltaC>() as u64);
    let cell_bytes = h.ncells.saturating_mul(size_of::<SiftScopeAbsorbedCellC>() as u64);
    if h.magic != SIFT_SCOPE_ABSORBED_DELTAS_MAGIC
        || h.seen == 0
        || h.ncells > slen
        || slen != parts_at.saturating_add(delta_bytes).saturating_add(cell_bytes)
    {
        return Err(crate::err_of(SiftStatus::ErrCorruptIndex, "corrupt scope object: absorbed column deltas section"));
    }
    out.seen = h.seen;
    out.ndeltas = h.nparts;
    out.ncells = h.ncells;
    read_and_validate_pair(
        sec,
        parts_at,
        (u64::from(h.nparts), h.ncells),
        (&mut out.deltas, &mut out.cells),
        |deltas_sl, cells_sl| {
            validate_absorbed_deltas(deltas_sl, cells_sl, || {
                sift_f2a_phase_visit_row_delta(14);
            })
        },
    )
}
fn compact_kept<E: Copy, V: Copy>(
    entries: &mut [E],
    vals: &mut [V],
    keep: impl Fn(u64) -> Result<bool, sift_host::SiftError>,
    get_meta: fn(&E) -> (u64, u64, u64),
    set_off: fn(&mut E, u64),
) -> Result<(u32, u64), sift_host::SiftError> {
    let (mut w, mut vw) = (0u32, 0u64);
    for i in 0..entries.len() {
        let mut e = entries[i];
        let (part_gen, off, len) = get_meta(&e);
        if !keep(part_gen)? {
            continue;
        }
        if len > 0 && vw != off {
            vals.copy_within(off as usize..(off + len) as usize, vw as usize);
        }
        set_off(&mut e, vw);
        vw += len;
        entries[w as usize] = e;
        w += 1;
    }
    Ok((w, vw))
}
unsafe fn insert_entry_slot<E: Copy>(arr: &mut *mut E, n: &mut u32, at: u32, val: E) {
    let old_n = *n as usize;
    let new_n = old_n + 1;
    let at_u = at as usize;
    // SAFETY: `arr` is null or allocated with `palloc`/`regrow_in` for `old_n` elements.
    unsafe {
        *arr = crate::cube::common::regrow_in(core::ptr::null_mut(), arr.cast(), new_n * size_of::<E>()).cast::<E>();
        let sl = sift_pg_base::guard::opt_slice_mut(*arr, new_n);
        if at_u < old_n {
            sl.copy_within(at_u..old_n, at_u + 1);
        }
        sl[at_u] = val;
        *n += 1;
    }
}
pub unsafe fn sift_rs_f2a_scope_absorbed_read(
    sec: Section<'_>,
    out: *mut SiftScopeAbsorbedC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hdr_sz = size_of::<SiftScopeAbsorbedHdrC>() as u64;
        let (or, slen, h) = {
            sift_f2a_phase_visit_row_delta(18);
            *out = sift_pg_base::zero::FromZeros::new_zeroed();
            let or = &mut *out;
            let slen = sec.len();
            if slen == 0 {
                return Ok(());
            }
            let h: SiftScopeAbsorbedHdrC = sec.read(0)?;
            (or, slen, h)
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
            return Err(crate::err_of(SiftStatus::ErrCorruptIndex, "corrupt scope object: absorbed rows section"));
        }
        if slen >= align8_u64(body) + 8 {
            read_deltas(sec, slen, align8_u64(body), or)?;
        }
        or.nentries = h.nentries;
        or.nrows = h.nrows;
        read_and_validate_pair(
            sec,
            hdr_sz,
            (u64::from(h.nentries), h.nrows),
            (&mut or.ent, &mut or.rows),
            validate_absorbed_rows,
        )
    }
}
pub fn sift_rs_f2a_scope_absorbed_write(
    out: &mut dyn ScopeOut,
    a: &SiftScopeAbsorbedC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &*a;
        let h = SiftScopeAbsorbedHdrC { magic: SIFT_SCOPE_ABSORBED_MAGIC, nentries: ar.nentries, nrows: ar.nrows };
        write_hdr_and_pair(&mut *out, &h, ar.entries(), sift_pg_base::guard::opt_slice(ar.rows, (ar.nrows) as usize))?;
        let st = out.pad();
        if !st.is_ok() || ar.seen == 0 {
            return st;
        }
        let dh = SiftScopeAbsorbedDeltasHdrC {
            magic: SIFT_SCOPE_ABSORBED_DELTAS_MAGIC,
            nparts: ar.ndeltas,
            seen: ar.seen,
            ncells: ar.ncells,
        };
        write_hdr_and_pair(&mut *out, &dh, ar.deltas(), sift_pg_base::guard::opt_slice(ar.cells, (ar.ncells) as usize))
    }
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
        let entries = ar.entries();
        let i = ent_lower_bound(entries, part_gen, granule);
        if i >= entries.len() || ent_cmp(part_gen, granule, &entries[i]) != Ordering::Equal {
            return ptr::null();
        }
        *n_out = entries[i].n;
        let all_rows = opt_slice(ar.rows, ar.nrows as usize);
        all_rows[entries[i].off as usize..].as_ptr()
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
        absorbed_span_rows(ar.entries(), part_gen, first, count)
    }
}
pub(crate) unsafe fn sift_scope_absorbed_add(
    a: *mut SiftScopeAbsorbedC,
    part_gen: u64,
    granule: u32,
    rows: &[u16],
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
        let entries = ar.entries();
        let i = ent_lower_bound(entries, part_gen, granule);
        let have = i < entries.len() && ent_cmp(part_gen, granule, &entries[i]) == Ordering::Equal;
        let (had, at) = if have {
            (entries[i].n, entries[i].off)
        } else if i < entries.len() {
            (0, entries[i].off)
        } else {
            (0, ar.nrows)
        };
        let old_nrows = ar.nrows as usize;
        let at_u = at as usize;
        let had_u = had as usize;
        let n_u = n as usize;
        let all_rows = opt_slice(ar.rows, old_nrows);
        let old_rows = &all_rows[at_u..at_u + had_u];
        let merged = merge_sorted_u16_rows(old_rows, rows);
        let new_nrows = old_nrows + n_u;
        ar.rows = crate::cube::common::regrow_in(core::ptr::null_mut(), ar.rows.cast(), new_nrows * size_of::<u16>())
            .cast::<u16>();
        let rows_mut = sift_pg_base::guard::opt_slice_mut(ar.rows, new_nrows);
        let tail_start = at_u + had_u;
        if tail_start < old_nrows {
            rows_mut.copy_within(tail_start..old_nrows, tail_start + n_u);
        }
        rows_mut[at_u..at_u + merged.len()].copy_from_slice(&merged);
        ar.nrows = new_nrows as u64;
        if !have {
            insert_entry_slot(
                &mut ar.ent,
                &mut ar.nentries,
                i as u32,
                SiftScopeAbsorbedEntC { part_gen, granule, n: 0, off: at },
            );
        }
        let ent_mut = sift_pg_base::guard::opt_slice_mut(ar.ent, ar.nentries as usize);
        ent_mut[i].n += n;
        for e in &mut ent_mut[(i + 1)..] {
            e.off += u64::from(n);
        }
    }
}
pub unsafe fn sift_rs_f2a_scope_absorbed_keep(
    a: &mut SiftScopeAbsorbedC,
    keep: SiftKeepPartFnC,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_row_delta(12);
        let ar = &mut *a;
        let retain = |part_gen| sift_f2a_call_keep_part(keep, arg, part_gen);
        let (w, rw) = compact_kept(
            sift_pg_base::guard::opt_slice_mut(ar.ent, ar.nentries as usize),
            sift_pg_base::guard::opt_slice_mut(ar.rows, ar.nrows as usize),
            retain,
            |e| (e.part_gen, e.off, u64::from(e.n)),
            |e, off| e.off = off,
        )?;
        ar.nentries = w;
        ar.nrows = rw;
        let (dw, cw) = compact_kept(
            sift_pg_base::guard::opt_slice_mut(ar.deltas, ar.ndeltas as usize),
            sift_pg_base::guard::opt_slice_mut(ar.cells, ar.ncells as usize),
            retain,
            |d| (d.part_gen, d.off, d.n),
            |d, off| d.off = off,
        )?;
        ar.ndeltas = dw;
        ar.ncells = cw;
        Ok(())
    }
}
pub unsafe fn sift_scope_absorbed_delta(a: *const SiftScopeAbsorbedC, part_gen: u64) -> *const SiftScopeAbsorbedDeltaC {
    if a.is_null() {
        return ptr::null();
    }
    unsafe {
        sift_f2a_phase_visit_row_delta(16);
        let ar = &*a;
        let deltas = ar.deltas();
        let i = delta_lower_bound(deltas, part_gen);
        if i < deltas.len() && deltas[i].part_gen == part_gen { &raw const deltas[i] } else { ptr::null() }
    }
}
pub(crate) fn sift_scope_absorbed_set_cells(
    a: Option<&mut SiftScopeAbsorbedC>,
    part_gen: u64,
    cells: &[SiftScopeAbsorbedCellC],
) {
    let n = cells.len() as u64;
    let Some(a) = a else {
        return;
    };
    unsafe {
        sift_f2a_phase_visit_row_delta(13);
        sift_f2a_phase_visit_row_delta(16);
        let ar = &mut *a;
        let deltas = ar.deltas();
        let i = delta_lower_bound(deltas, part_gen);
        let have = i < deltas.len() && deltas[i].part_gen == part_gen;
        let (had, at) = if have {
            (deltas[i].n, deltas[i].off)
        } else if i < deltas.len() {
            (0, deltas[i].off)
        } else {
            (0, ar.ncells)
        };
        let digest = absorbed_cells_digest(cells);
        let old_ncells = ar.ncells as usize;
        let at_u = at as usize;
        let had_u = had as usize;
        let n_u = n as usize;
        let new_ncells = old_ncells - had_u + n_u;
        let cap_cells = old_ncells.max(new_ncells);
        if n > had {
            ar.cells = crate::cube::common::regrow_in(
                core::ptr::null_mut(),
                ar.cells.cast(),
                new_ncells * size_of::<SiftScopeAbsorbedCellC>(),
            )
            .cast::<SiftScopeAbsorbedCellC>();
        }
        let cells_mut = sift_pg_base::guard::opt_slice_mut(ar.cells, cap_cells);
        let tail_start = at_u + had_u;
        if tail_start < old_ncells && n_u != had_u {
            cells_mut.copy_within(tail_start..old_ncells, at_u + n_u);
        }
        if n_u > 0 {
            cells_mut[at_u..at_u + n_u].copy_from_slice(cells);
        }
        ar.ncells = new_ncells as u64;
        if have && n == 0 {
            let dm = sift_pg_base::guard::opt_slice_mut(ar.deltas, ar.ndeltas as usize);
            dm.copy_within(i + 1.., i);
            ar.ndeltas -= 1;
        } else if !have && n > 0 {
            insert_entry_slot(
                &mut ar.deltas,
                &mut ar.ndeltas,
                i as u32,
                SiftScopeAbsorbedDeltaC { part_gen, digest, off: at, n },
            );
        }
        let deltas_mut = if ar.ndeltas == 0 {
            &mut [][..]
        } else {
            sift_pg_base::guard::opt_slice_mut(ar.deltas, ar.ndeltas as usize)
        };
        if n > 0 {
            deltas_mut[i] = SiftScopeAbsorbedDeltaC { part_gen, digest, off: at, n };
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
        let all_cells = opt_slice(ar.cells, ar.ncells as usize);
        let off = d.off as usize;
        let part_cells = &all_cells[off..off + d.n as usize];
        let (lo, end) = absorbed_granule_cell_range(part_cells, granule);
        *n_out = (end - lo) as u32;
        if lo == end { ptr::null() } else { part_cells[lo..].as_ptr() }
    }
}
