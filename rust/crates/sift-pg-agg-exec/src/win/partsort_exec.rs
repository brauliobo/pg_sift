use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_NUM128, SVEC_STRVIEW};
use crate::c::sift_host_free;
use crate::common::pg_alloc_bytes;
use crate::leaf::{create_allocset, datum_column};
use crate::views::VecView;
use crate::win::partsort::{
    CPartSort, CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut, PS_MIN_CAP, PsCol, SIFT_CELL_STATE_NAN,
    SIFT_CELL_STATE_NULL, SIFT_CELL_STATE_VALUE, arena_copy, cell_cmp, free_chunks, key_cmp, release_chunks, resize,
    sift_r3_datum_copy_in, sift_r3_datum_size, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_ps_datum_cmp,
    sift_r3_ps_src_next, sift_r3_ps_vtable, sift_win_ps_elem_size, sift_win_ps_type_ok, sv_cmp,
};
use crate::win::spill_run::sift_win_spill_put;
use core::cmp::Ordering;
use core::mem::size_of;
use core::ptr;
use sift_abi::float::f8_cmp;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMemCtx};
use sift_pg_base::pg::{PgBox, borrow::PgRef};
use sift_vec::{STRVIEW_INLINE_MAX, VEC_LEN};

#[inline]
pub(super) fn vec_state_at(v: &VecView<'_>, r: usize) -> u8 {
    if v.is_nan(r) {
        SIFT_CELL_STATE_NAN
    } else if !v.is_valid(r) {
        SIFT_CELL_STATE_NULL
    } else {
        SIFT_CELL_STATE_VALUE
    }
}

#[inline]
fn batch_active(mask: Option<&[u64]>, r: usize) -> bool {
    mask.is_none_or(|m| ((m[r >> 6] >> (r & 63)) & 1) != 0)
}

#[inline]
fn arrays_full(ps: &CPartSort) -> bool {
    if ps.n < ps.cap {
        return false;
    }
    let mut esz = 8u64;
    for c in 0..(ps.spec.ncols as usize) {
        esz = esz.max(ps.col[c].esz as u64);
    }
    u64::from(ps.cap) * 2 * esz > PG_MAX_ALLOC_SIZE as u64
}

#[inline]
fn over_budget(ps: &CPartSort) -> bool {
    ps.bytes > ps.spec.max_bytes || arrays_full(ps)
}

fn same_partition(ps: &CPartSort, r: usize) -> Result<bool, SiftError> {
    let np = ps.spec.n_part as usize;
    unsafe {
        let part_slots = opt_slice(ps.spec.part_slot, np);
        let cols = opt_slice(ps.ib.col, ps.spec.ncols as usize);
        for &slot_i in part_slots {
            let slot = slot_i as usize;
            let vv = VecView::with_len(&cols[slot], r + 1);
            let c = &ps.col[slot];
            let st = vec_state_at(&vv, r);
            if st != *c.valid {
                return Ok(false);
            }
            if st != SIFT_CELL_STATE_VALUE {
                continue;
            }
            match vv.ty() {
                SVEC_BOOL => {
                    if (vv.u8s()[r] != 0) != (*c.data != 0) {
                        return Ok(false);
                    }
                }
                SVEC_I32 => {
                    if vv.i32s()[r] != ptr::read_unaligned(c.data.cast::<i32>()) {
                        return Ok(false);
                    }
                }
                SVEC_F64 => {
                    if f8_cmp(vv.f64s()[r], ptr::read_unaligned(c.data.cast::<f64>())) != 0 {
                        return Ok(false);
                    }
                }
                SVEC_NUM128 => {
                    if vv.wide_raws()[r] != *c.data.cast::<[u64; 2]>() {
                        return Ok(false);
                    }
                }
                SVEC_STRVIEW => {
                    let a = &vv.strviews()[r];
                    let b = &*c.data.cast::<CSiftStrView>();
                    if sv_cmp(a, b, c.collid)? != 0 {
                        return Ok(false);
                    }
                }
                SVEC_DATUM => {
                    let a = vv.u64s()[r];
                    let b = ptr::read_unaligned(c.data.cast::<u64>());
                    if sift_r3_ps_datum_cmp(c, c.collid, a, b)? != 0 {
                        return Ok(false);
                    }
                }
                _ => {
                    if vv.i64s()[r] != ptr::read_unaligned(c.data.cast::<i64>()) {
                        return Ok(false);
                    }
                }
            }
        }
    }
    Ok(true)
}

fn put_spill_row<'a>(
    ps: &mut CPartSort,
    tag: u64,
    mut at: impl FnMut(&CPartSort, usize) -> (u8, &'a [u8]),
) -> Result<(), SiftError> {
    let mut state = [0u8; SIFT_AGG_MAX_COLS];
    let mut cell = [&[][..]; SIFT_AGG_MAX_COLS];
    let nc = ps.spec.ncols as usize;
    for c in 0..nc {
        let (st, bytes) = at(ps, c);
        state[c] = st;
        if st == SIFT_CELL_STATE_VALUE {
            cell[c] = bytes;
        }
    }
    unsafe { sift_win_spill_put(&mut *ps.sp.cast(), tag, &state[..nc], &cell[..nc]) }
}

fn put_batch_row(ps: &mut CPartSort, r: usize) -> Result<(), SiftError> {
    unsafe {
        let tag = opt_slice(ps.ib.tag, r + 1).get(r).copied().unwrap_or(0);
        put_spill_row(ps, tag, |ps, c| {
            let v = &opt_slice(ps.ib.col, ps.spec.ncols as usize)[c];
            let st = vec_state_at(&VecView::with_len(v, r + 1), r);
            let bytes = if st == SIFT_CELL_STATE_VALUE {
                let width = ps.col[c].esz;
                &opt_slice(v.data_mut_ptr().cast::<u8>(), (r + 1) * width)[r * width..]
            } else {
                &[]
            };
            (st, bytes)
        })
    }
}

fn put_held_row(ps: &mut CPartSort, i: usize) -> Result<(), SiftError> {
    put_spill_row(ps, ps.tag[i], |ps, c| unsafe {
        let st = opt_slice(ps.col[c].valid, i + 1)[i];
        let bytes = if st == SIFT_CELL_STATE_VALUE {
            let width = ps.col[c].esz;
            &opt_slice(ps.col[c].data, (i + 1) * width)[i * width..]
        } else {
            &[]
        };
        (st, bytes)
    })
}

fn retain(ps: &mut CPartSort, take: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let (old, nc, cap) = (ps.chunks, ps.spec.ncols as usize, ps.cap as usize);
        let (mut o, mut strings) = (0usize, 0u64);
        ps.chunks = ptr::null_mut();
        let res = (|| -> Result<(), SiftError> {
            for (i, &keep) in take.iter().enumerate() {
                if keep == 0 {
                    continue;
                }
                for c in 0..nc {
                    let (ct, esz, byval, typlen, data, valid) = {
                        let pc = &ps.col[c];
                        (pc.r#type, pc.esz, pc.typbyval, pc.typlen, pc.data, pc.valid)
                    };
                    let data_s = opt_slice_mut(data, cap * esz);
                    data_s.copy_within(i * esz..(i + 1) * esz, o * esz);
                    let valid_s = opt_slice_mut(valid, cap);
                    let vstate = valid_s[i];
                    valid_s[o] = vstate;
                    if ct == SVEC_STRVIEW && vstate == SIFT_CELL_STATE_VALUE {
                        let sv = &mut *data_s[o * 16..].as_mut_ptr().cast::<CSiftStrView>();
                        if sv.len as usize > STRVIEW_INLINE_MAX {
                            sv.u.ptr = arena_copy(ps, sv.as_bytes())?.as_ptr().cast();
                            strings += u64::from(sv.len);
                        }
                    } else if ct == SVEC_DATUM && !byval && vstate == SIFT_CELL_STATE_VALUE {
                        let d = u64::from_ne_bytes(data_s[o * 8..(o + 1) * 8].try_into().unwrap_or([0; 8]));
                        strings += sift_r3_datum_size(d, byval, typlen)? as u64;
                    }
                }
                ps.tag[o] = ps.tag[i];
                o += 1;
            }
            Ok(())
        })();
        free_chunks(PgBox::from_raw(old));
        res?;
        ps.bytes = ps.row_bytes * (o as u64) + strings;
        ps.n = o as u32;
        Ok(())
    }
}

fn start_spill(ps: &mut CPartSort) -> Result<(), SiftError> {
    unsafe {
        let take = pg_alloc_bytes(ps.cx, ps.n as usize, 1, true)?;
        let res = (|| -> Result<(), SiftError> {
            ps.sp =
                crate::win::spill_run::sift_win_spill_begin(&*ps.cx, &ps.spec, ps.spec.max_bytes)?.into_raw().cast();
            for i in 0..(ps.n as usize) {
                check_interrupts()?;
                put_held_row(ps, i)?;
            }
            let selected = crate::guard::opt_slice_mut(take, ps.n as usize);
            selected[0] = 1;
            retain(ps, selected)
        })();
        sift_host_free(take);
        res?;
        if ps.cap > PS_MIN_CAP {
            resize(ps, PS_MIN_CAP)?;
        }
    }
    Ok(())
}

fn add_row(ps: &mut CPartSort, r: usize) -> Result<(), SiftError> {
    unsafe {
        if !ps.sp.is_null() {
            return put_batch_row(ps, r);
        }
        let i = ps.n;
        if i + 1 > ps.cap {
            let cap = ps.cap.max(PS_MIN_CAP).max((i + 1).next_power_of_two());
            resize(ps, cap)?;
        }
        let (idx, nc, cap) = (i as usize, ps.spec.ncols as usize, ps.cap as usize);
        for (c, v) in opt_slice(ps.ib.col, nc).iter().enumerate() {
            let (ct, esz, byval, typlen, data, valid) = {
                let pc = &ps.col[c];
                (pc.r#type, pc.esz, pc.typbyval, pc.typlen, pc.data, pc.valid)
            };
            let vv = VecView::with_len(v, r + 1);
            let state = vec_state_at(&vv, r);
            opt_slice_mut(valid, cap)[idx] = state;
            let dst_all = opt_slice_mut(data, cap * esz);
            dst_all[idx * esz..(idx + 1) * esz].fill(0);
            if state != SIFT_CELL_STATE_VALUE {
                continue;
            }
            if ct == SVEC_DATUM && !byval {
                let d_in = vv.u64s()[r];
                let copied = sift_r3_datum_copy_in(McxtRef::from_raw(ps.part_mem), d_in, byval, typlen)?;
                dst_all[idx * 8..(idx + 1) * 8].copy_from_slice(&copied.to_ne_bytes());
                ps.bytes += sift_r3_datum_size(copied, byval, typlen)? as u64;
                continue;
            }
            let src_all = opt_slice(v.data_mut_ptr().cast::<u8>(), (r + 1) * esz);
            dst_all[idx * esz..(idx + 1) * esz].copy_from_slice(&src_all[r * esz..(r + 1) * esz]);
            if ct == SVEC_STRVIEW {
                let sv = &mut *dst_all[idx * 16..].as_mut_ptr().cast::<CSiftStrView>();
                if sv.len as usize > STRVIEW_INLINE_MAX {
                    sv.u.ptr = arena_copy(ps, sv.as_bytes())?.as_ptr().cast();
                    ps.bytes += u64::from(sv.len);
                }
            }
        }
        ps.tag[idx] = opt_slice(ps.ib.tag, r + 1).get(r).copied().unwrap_or(0);
        ps.bytes += ps.row_bytes;
        ps.n += 1;
        Ok(())
    }
}

fn sort_rows(ps: &mut CPartSort) -> Result<(), SiftError> {
    let n = ps.n as usize;
    unsafe {
        let perm_ptr = ps.perm.as_mut_ptr();
        let perm = opt_slice_mut(perm_ptr, n);
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u32;
        }
        if ps.spec.n_ord > 0 && n > 1 {
            let mut err_slot = None;
            let ps_ref: &CPartSort = &*(ps as *const CPartSort);
            let n_ord = ps_ref.spec.n_ord as usize;
            perm.sort_by(|&a, &b| {
                if err_slot.is_some() {
                    return Ordering::Equal;
                }
                for key in opt_slice(ps_ref.spec.ord, n_ord) {
                    match key_cmp(ps_ref, key, a as usize, b as usize) {
                        Ok(0) => {}
                        Ok(c) => {
                            return if c < 0 { Ordering::Less } else { Ordering::Greater };
                        }
                        Err(e) => {
                            err_slot = Some(e);
                            return Ordering::Equal;
                        }
                    }
                }
                a.cmp(&b)
            });
            if let Some(e) = err_slot {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn compact(ps: &mut CPartSort) -> Result<(), SiftError> {
    unsafe {
        let take = pg_alloc_bytes(ps.cx, ps.n as usize, 1, true)?;
        let res = (|| -> Result<(), SiftError> {
            sort_rows(ps)?;
            let selected = opt_slice_mut(take, ps.n as usize);
            for &row in &ps.perm[..ps.spec.keep as usize] {
                selected[row as usize] = 1;
            }
            retain(ps, selected)
        })();
        sift_host_free(take);
        res
    }
}

fn limit_partition(ps: &mut CPartSort) -> Result<(), SiftError> {
    if !ps.sp.is_null() {
        return Ok(());
    }
    let keep = ps.spec.keep;
    let pressure = over_budget(ps);
    if keep > 0 && u64::from(ps.n) > keep && ((ps.n >= 4096 && u64::from(ps.n / 2) >= keep) || pressure) {
        compact(ps)?;
        if !pressure || (ps.bytes <= ps.spec.max_bytes / 2 && !arrays_full(ps) && ps.n <= ps.cap / 2) {
            return Ok(());
        }
    }
    if pressure {
        return start_spill(ps);
    }
    Ok(())
}

fn fill_partition(ps: &mut CPartSort) -> Result<bool, SiftError> {
    unsafe {
        ps.n = 0;
        ps.bytes = 0;
        release_chunks(ps);
        loop {
            check_interrupts()?;
            if !ps.ib_live || ps.ipos >= ps.ib.n {
                ps.ib_live = if !ps.eof { sift_r3_ps_src_next(&mut *ps.in_src, &mut ps.ib)? } else { false };
                ps.ipos = 0;
                if !ps.ib_live {
                    ps.eof = true;
                    break;
                }
            }
            let bmask = (!ps.ib.mask.is_null()).then(|| opt_slice(ps.ib.mask, usize::from(ps.ib.n).div_ceil(64)));
            while ps.ipos < ps.ib.n {
                let r = usize::from(ps.ipos);
                if !batch_active(bmask, r) {
                    ps.ipos += 1;
                    continue;
                }
                if ps.n > 0 && !same_partition(ps, r)? {
                    return Ok(true);
                }
                add_row(ps, r)?;
                ps.ipos += 1;
                limit_partition(ps)?;
            }
        }
        Ok(ps.n > 0)
    }
}

fn peers_of(ps: &mut CPartSort) -> Result<(), SiftError> {
    let (n_ord, n) = (ps.spec.n_ord as usize, ps.n as usize);
    unsafe {
        let perm_ptr = ps.perm.as_ptr();
        let perm = opt_slice(perm_ptr, n);
        for (k, key) in opt_slice(ps.spec.ord, n_ord).iter().enumerate() {
            let mut no = 0i64;
            let peer_ptr = ps.peer_mut(k).as_mut_ptr();
            let peer_k = opt_slice_mut(peer_ptr, n);
            let c = &ps.col[key.slot as usize];
            let valids = opt_slice(c.valid, n);
            for i in 0..n {
                check_interrupts()?;
                if i > 0 {
                    let (a, b) = (perm[i - 1] as usize, perm[i] as usize);
                    let (sa, sb) = (valids[a], valids[b]);
                    let differs = if sa != sb {
                        true
                    } else if sa == SIFT_CELL_STATE_VALUE {
                        cell_cmp(c, a, b, key.collid)? != 0
                    } else {
                        false
                    };
                    if differs {
                        no += 1;
                    }
                }
                peer_k[i] = no;
            }
        }
    }
    Ok(())
}

fn spill_batch(ps: &mut CPartSort) -> Result<u16, SiftError> {
    let (nc, no) = (ps.spec.ncols as usize, ps.spec.n_ord as usize);
    unsafe {
        sift_r3_mcxt_reset(ps.bcx);
        let mut o = CSiftWinSpillOut {
            cx: ps.bcx,
            col: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
            state: [ptr::null_mut(); SIFT_AGG_MAX_COLS],
            tag: ps.otag.as_mut_ptr(),
            peer: ps.spill_peer,
        };
        o.col[..nc].copy_from_slice(&ps.obuf[..nc]);
        for c in 0..nc {
            o.state[c] = ps.ostate[c].as_mut_ptr();
        }
        for (dst, src) in opt_slice_mut(o.peer, no).iter_mut().zip(opt_slice_mut(ps.speer, no)) {
            *dst = src.as_mut_ptr();
        }
        let m = crate::leaf::direct::try_pg(|| {
            crate::win::spill_run::sift_win_spill_read(&mut *ps.sp.cast(), VEC_LEN as u16, &o)
        })?;
        for c in 0..nc {
            ps.seal_column(c, m)?;
        }
        for (k, src) in opt_slice(ps.speer, no).iter().enumerate() {
            ps.synthetic_column(nc + 1 + k, m, Some(src))?;
        }
        Ok(m)
    }
}

fn ps_next_inner(ps: &mut CPartSort, out: &mut CSiftAggBatch) -> Result<bool, SiftError> {
    unsafe {
        let m = loop {
            if !ps.sp.is_null() {
                let m = spill_batch(ps)?;
                if m > 0 {
                    break m;
                }
                crate::win::spill_run::sift_win_spill_end(PgBox::from_raw(ps.sp.cast()));
                ps.sp = ptr::null_mut();
                ps.n = 0;
                ps.opos = 0;
            } else if ps.opos < ps.n {
                break ps.memory_batch()?;
            }
            if !fill_partition(ps)? {
                return Ok(false);
            }
            if !ps.sp.is_null() {
                crate::leaf::direct::try_pg(|| crate::win::spill_run::sift_win_spill_sort(&mut *ps.sp.cast()))?;
            } else {
                sort_rows(ps)?;
                peers_of(ps)?;
            }
            ps.part_no += 1;
            ps.opos = 0;
        };
        let part_slot = ps.spec.ncols as usize;
        ps.synthetic_column(part_slot, m, None)?;
        *out = CSiftAggBatch {
            n: m,
            col: ps.ovec.as_ptr(),
            masks: ptr::null(),
            mask: ptr::null(),
            tag: ps.otag.as_ptr(),
            raises: ptr::null(),
        };
        Ok(true)
    }
}

pub extern "C" fn sift_rs_ps_next(
    ps_ptr: Option<&mut CPartSort>,
    out: Option<&mut CSiftAggBatch>,
    got_out: Option<&mut bool>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let res = (|| {
        let ps = ps_ptr.ok_or_else(|| SiftError::invariant("missing partsort"))?;
        let out = out.ok_or_else(|| SiftError::invariant("missing batch"))?;
        let got_out = got_out.ok_or_else(|| SiftError::invariant("missing got_out"))?;
        ps_next_inner(ps, out).map(|got| *got_out = got)
    })();
    unsafe { crate::common::status(res, err.as_ptr()) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_ps_close(ps_ptr: Option<PgBox<'_, CPartSort>>) {
    let Some(mut ps) = ps_ptr else { return };
    unsafe {
        crate::leaf::direct::sift_leaf_source_close(ps.in_src.cast());
        if !ps.sp.is_null() {
            crate::win::spill_run::sift_win_spill_end(PgBox::from_raw(ps.sp.cast()));
        }
        release_chunks(&mut ps);
        sift_r3_mcxt_delete(ps.bcx);
        sift_r3_mcxt_delete(ps.part_mem);
        ps.free_buffers();
        sift_host_free(ps.into_raw());
    }
}

pub(crate) fn sift_win_partsort_open<'a>(
    cx: McxtRef<'a>,
    in_src: PgRef<'a, CSiftAggSource>,
    sp: &CSiftWinPsSpec,
) -> Result<PgRef<'a, CSiftAggSource>, SiftError> {
    unsafe {
        if sp.ncols as usize > SIFT_AGG_MAX_COLS {
            return Err(SiftError::invariant("window: too many columns to sort"));
        }
        let ps = &mut *crate::abi::vec::allocate(cx.as_ptr(), size_of::<CPartSort>(), 8, true)?.cast::<CPartSort>();
        ps.in_src = in_src.as_ptr();
        ps.cx = cx.as_ptr();
        ps.spec = *sp;
        let (nc, no) = (sp.ncols as usize, sp.n_ord as usize);
        ps.row_bytes = 8 + 4 + 8 * (no as u64);
        let parent = cx;
        ps.bcx = PgMemCtx::small(parent, c"sift window spill batch")?.into_raw();
        ps.part_mem = create_allocset(parent, c"sift window partsort mem")?.into_raw();
        for c in 0..nc {
            let ct = sp.r#type[c];
            if !sift_win_ps_type_ok(ct) {
                return Err(SiftError::invariant("window: a column of a type the partition sort does not hold"));
            }
            let esz = sift_win_ps_elem_size(ct);
            ps.col[c] = PsCol {
                r#type: ct,
                esz,
                typid: sp.typid[c],
                collid: sp.collid[c],
                typlen: 0,
                typbyval: false,
                cmp_set: false,
                cmp_fn: ptr::null_mut(),
                data: ptr::null_mut(),
                valid: ptr::null_mut(),
            };
            if ct == SVEC_DATUM && sp.typid[c] != 0 {
                let (tl, bv, cf) = datum_column(cx, sp.typid[c])?;
                (ps.col[c].typlen, ps.col[c].typbyval, ps.col[c].cmp_fn) =
                    (tl, bv, cf.map_or(ptr::null_mut(), |cmp| cmp.as_ptr().cast()));
                ps.col[c].cmp_set = !ps.col[c].cmp_fn.is_null();
            }
            ps.row_bytes += (esz as u64) + 1;
        }
        ps.alloc_output_bufs(cx, nc, no)?;
        sift_r3_ps_vtable(&mut ps.src.next, &mut ps.src.fetch, &mut ps.src.close);
        ps.src.skip = None;
        sift_pg_base::pg::planner::live(&raw mut ps.src)
    }
}
