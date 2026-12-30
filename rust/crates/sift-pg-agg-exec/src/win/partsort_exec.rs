use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::c::sift_host_free;
use crate::common::pg_alloc_bytes;
use crate::leaf::{create_allocset, datum_column};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::rows_abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use crate::win::partsort::{
    CPartSort, CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut, PS_MIN_CAP, PsCol,
    SIFT_CELL_STATE_NAN, SIFT_CELL_STATE_NULL, SIFT_CELL_STATE_VALUE, arena_copy, cell_cmp,
    free_chunks, key_cmp, release_chunks, resize, sift_r3_datum_copy_in, sift_r3_datum_size,
    sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_ps_datum_cmp, sift_r3_ps_spill_begin,
    sift_r3_ps_spill_end, sift_r3_ps_spill_put, sift_r3_ps_spill_read, sift_r3_ps_spill_sort,
    sift_r3_ps_src_close, sift_r3_ps_src_next, sift_r3_ps_vtable, sift_win_ps_elem_size,
    sift_win_ps_type_ok, sv_cmp,
};
use core::cell::RefCell;
use core::cmp::Ordering;
use core::mem::size_of;
use core::ptr;
use sift_abi::float::f8_cmp;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;
use sift_vec::{VEC_LEN, VEC_WORDS};

#[inline]
unsafe fn vec_state_at(v: &CSiftVec, r: usize) -> u8 {
    unsafe {
        if !v.nan.is_null() && ((*v.nan.add(r >> 6) >> (r & 63)) & 1) != 0 {
            SIFT_CELL_STATE_NAN
        } else if !v.all_valid && ((*v.valid.add(r >> 6) >> (r & 63)) & 1) == 0 {
            SIFT_CELL_STATE_NULL
        } else {
            SIFT_CELL_STATE_VALUE
        }
    }
}

#[inline]
fn batch_active(b: &CSiftAggBatch, r: usize) -> bool {
    if b.mask.is_null() {
        true
    } else {
        ((unsafe { *b.mask.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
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

unsafe fn same_partition(ps: &CPartSort, r: usize) -> Result<bool, SiftError> {
    let np = ps.spec.n_part as usize;
    unsafe {
        for k in 0..np {
            let slot = *ps.spec.part_slot.add(k) as usize;
            let v = &*ps.ib.col.add(slot);
            let c = &ps.col[slot];
            let st = vec_state_at(v, r);
            if st != *c.valid {
                return Ok(false);
            }
            if st != SIFT_CELL_STATE_VALUE {
                continue;
            }
            match v.r#type {
                SVEC_BOOL => {
                    if (*v.data.cast::<u8>().add(r) != 0) != (*c.data != 0) {
                        return Ok(false);
                    }
                }
                SVEC_I32 => {
                    if ptr::read_unaligned(v.data.cast::<i32>().add(r))
                        != ptr::read_unaligned(c.data.cast::<i32>())
                    {
                        return Ok(false);
                    }
                }
                SVEC_F64 => {
                    if f8_cmp(
                        ptr::read_unaligned(v.data.cast::<f64>().add(r)),
                        ptr::read_unaligned(c.data.cast::<f64>()),
                    ) != 0
                    {
                        return Ok(false);
                    }
                }
                SVEC_NUM128 => {
                    if *v.data.cast::<[u64; 2]>().add(r) != *c.data.cast::<[u64; 2]>() {
                        return Ok(false);
                    }
                }
                SVEC_STRVIEW => {
                    let a = &*v.data.cast::<CSiftStrView>().add(r);
                    let b = &*c.data.cast::<CSiftStrView>();
                    if sv_cmp(a, b, c.collid)? != 0 {
                        return Ok(false);
                    }
                }
                SVEC_DATUM => {
                    let a = ptr::read_unaligned(v.data.cast::<u64>().add(r));
                    let b = ptr::read_unaligned(c.data.cast::<u64>());
                    let mut cmp = 0i32;
                    sift_r3_ps_datum_cmp(c.cmp_fn.cast(), c.collid, a, b, &mut cmp)?;
                    if cmp != 0 {
                        return Ok(false);
                    }
                }
                _ => {
                    if ptr::read_unaligned(v.data.cast::<i64>().add(r))
                        != ptr::read_unaligned(c.data.cast::<i64>())
                    {
                        return Ok(false);
                    }
                }
            }
        }
    }
    Ok(true)
}

unsafe fn put_batch_row(ps: &mut CPartSort, r: usize) -> Result<(), SiftError> {
    let mut state = [0u8; SIFT_AGG_MAX_COLS];
    let mut cell = [ptr::null::<u8>(); SIFT_AGG_MAX_COLS];
    let nc = ps.spec.ncols as usize;
    unsafe {
        for (c, v) in sift_pg_base::guard::opt_slice(ps.ib.col, nc)
            .iter()
            .enumerate()
        {
            state[c] = vec_state_at(v, r);
            cell[c] = v.data.cast::<u8>().add(r * ps.col[c].esz);
        }
        let tag = if !ps.ib.tag.is_null() {
            *ps.ib.tag.add(r)
        } else {
            0
        };
        sift_r3_ps_spill_put(ps.sp.cast(), tag, state.as_ptr(), cell.as_ptr())
    }
}

unsafe fn put_held_row(ps: &mut CPartSort, i: usize) -> Result<(), SiftError> {
    let mut state = [0u8; SIFT_AGG_MAX_COLS];
    let mut cell = [ptr::null::<u8>(); SIFT_AGG_MAX_COLS];
    let nc = ps.spec.ncols as usize;
    unsafe {
        for c in 0..nc {
            state[c] = *ps.col[c].valid.add(i);
            cell[c] = ps.col[c].data.add(i * ps.col[c].esz);
        }
        sift_r3_ps_spill_put(ps.sp.cast(), *ps.tag.add(i), state.as_ptr(), cell.as_ptr())
    }
}

unsafe fn retain(ps: &mut CPartSort, take: &[u8]) -> Result<(), SiftError> {
    unsafe {
        let (old, nc) = (ps.chunks, ps.spec.ncols as usize);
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
                    ptr::copy(data.add(i * esz), data.add(o * esz), esz);
                    let vstate = *valid.add(i);
                    *valid.add(o) = vstate;
                    if ct == SVEC_STRVIEW && vstate == SIFT_CELL_STATE_VALUE {
                        let sv = &mut *data.cast::<CSiftStrView>().add(o);
                        if sv.len > 12 {
                            sv.u.ptr = arena_copy(ps, sv.u.ptr.cast(), sv.len)?.cast();
                            strings += u64::from(sv.len);
                        }
                    } else if ct == SVEC_DATUM && !byval && vstate == SIFT_CELL_STATE_VALUE {
                        let d = ptr::read_unaligned(data.cast::<u64>().add(o));
                        let mut sz = 0usize;
                        sift_r3_datum_size(d, byval, typlen, &mut sz)?;
                        strings += sz as u64;
                    }
                }
                *ps.tag.add(o) = *ps.tag.add(i);
                o += 1;
            }
            Ok(())
        })();
        free_chunks(old);
        res?;
        ps.bytes = ps.row_bytes * (o as u64) + strings;
        ps.n = o as u32;
        Ok(())
    }
}

unsafe fn start_spill(ps: &mut CPartSort) -> Result<(), SiftError> {
    unsafe {
        let take = pg_alloc_bytes(ps.cx, ps.n as usize, 1, true)?;
        let res = (|| -> Result<(), SiftError> {
            sift_r3_ps_spill_begin(
                ps.cx,
                &ps.spec,
                ps.spec.max_bytes,
                &mut *(&raw mut ps.sp).cast(),
            )?;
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

unsafe fn add_row(ps: &mut CPartSort, r: usize) -> Result<(), SiftError> {
    unsafe {
        if !ps.sp.is_null() {
            return put_batch_row(ps, r);
        }
        let i = ps.n;
        if i + 1 > ps.cap {
            let mut cap = ps.cap.max(PS_MIN_CAP);
            while cap < i + 1 {
                cap *= 2;
            }
            resize(ps, cap)?;
        }
        let (idx, nc) = (i as usize, ps.spec.ncols as usize);
        for (c, v) in sift_pg_base::guard::opt_slice(ps.ib.col, nc)
            .iter()
            .enumerate()
        {
            let (ct, esz, byval, typlen, data, valid) = {
                let pc = &ps.col[c];
                (pc.r#type, pc.esz, pc.typbyval, pc.typlen, pc.data, pc.valid)
            };
            let state = vec_state_at(v, r);
            *valid.add(idx) = state;
            sift_pg_base::guard::opt_slice_mut(data.add(idx * esz), esz).fill(0);
            if state != SIFT_CELL_STATE_VALUE {
                continue;
            }
            if ct == SVEC_DATUM && !byval {
                let d_in = ptr::read_unaligned(v.data.cast::<u64>().add(r));
                let mut copied = 0u64;
                sift_r3_datum_copy_in(ps.part_mem, d_in, byval, typlen, &mut copied)?;
                ptr::write_unaligned(data.cast::<u64>().add(idx), copied);
                let mut sz = 0usize;
                sift_r3_datum_size(copied, byval, typlen, &mut sz)?;
                ps.bytes += sz as u64;
                continue;
            }
            ptr::copy_nonoverlapping(v.data.cast::<u8>().add(r * esz), data.add(idx * esz), esz);
            if ct == SVEC_STRVIEW {
                let sv = &mut *data.cast::<CSiftStrView>().add(idx);
                if sv.len > 12 {
                    sv.u.ptr = arena_copy(ps, sv.u.ptr.cast(), sv.len)?.cast();
                    ps.bytes += u64::from(sv.len);
                }
            }
        }
        *ps.tag.add(idx) = if !ps.ib.tag.is_null() {
            *ps.ib.tag.add(r)
        } else {
            0
        };
        ps.bytes += ps.row_bytes;
        ps.n += 1;
        Ok(())
    }
}

unsafe fn sort_rows(ps: &mut CPartSort) -> Result<(), SiftError> {
    let n = ps.n as usize;
    unsafe {
        let perm = crate::guard::opt_slice_mut(ps.perm, n);
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u32;
        }
        if ps.spec.n_ord > 0 && n > 1 {
            let err_slot = RefCell::new(None);
            let ps_ref: &CPartSort = &*(ps as *const CPartSort);
            let n_ord = ps_ref.spec.n_ord as usize;
            perm.sort_by(|&a, &b| {
                if err_slot.borrow().is_some() {
                    return Ordering::Equal;
                }
                for key in sift_pg_base::guard::opt_slice(ps_ref.spec.ord, n_ord) {
                    match key_cmp(ps_ref, key, a as usize, b as usize) {
                        Ok(0) => {}
                        Ok(c) => {
                            return if c < 0 {
                                Ordering::Less
                            } else {
                                Ordering::Greater
                            };
                        }
                        Err(e) => {
                            *err_slot.borrow_mut() = Some(e);
                            return Ordering::Equal;
                        }
                    }
                }
                a.cmp(&b)
            });
            if let Some(e) = err_slot.into_inner() {
                return Err(e);
            }
        }
    }
    Ok(())
}

unsafe fn compact(ps: &mut CPartSort) -> Result<(), SiftError> {
    unsafe {
        let take = pg_alloc_bytes(ps.cx, ps.n as usize, 1, true)?;
        let res = (|| -> Result<(), SiftError> {
            sort_rows(ps)?;
            let selected = crate::guard::opt_slice_mut(take, ps.n as usize);
            for &row in crate::guard::opt_slice(ps.perm, ps.spec.keep as usize) {
                selected[row as usize] = 1;
            }
            retain(ps, selected)
        })();
        sift_host_free(take);
        res
    }
}

unsafe fn limit_partition(ps: &mut CPartSort) -> Result<(), SiftError> {
    unsafe {
        if !ps.sp.is_null() {
            return Ok(());
        }
        let keep = ps.spec.keep;
        let pressure = over_budget(ps);
        if keep > 0
            && u64::from(ps.n) > keep
            && ((ps.n >= 4096 && u64::from(ps.n / 2) >= keep) || pressure)
        {
            compact(ps)?;
            if !pressure
                || (ps.bytes <= ps.spec.max_bytes / 2 && !arrays_full(ps) && ps.n <= ps.cap / 2)
            {
                return Ok(());
            }
        }
        if pressure {
            return start_spill(ps);
        }
        Ok(())
    }
}

unsafe fn fill_partition(ps: &mut CPartSort) -> Result<bool, SiftError> {
    unsafe {
        ps.n = 0;
        ps.bytes = 0;
        release_chunks(ps);
        loop {
            check_interrupts()?;
            if !ps.ib_live || ps.ipos >= ps.ib.n {
                let mut got = false;
                if !ps.eof {
                    sift_r3_ps_src_next(ps.in_src, &mut ps.ib, &mut got)?;
                }
                ps.ib_live = got;
                ps.ipos = 0;
                if !ps.ib_live {
                    ps.eof = true;
                    break;
                }
            }
            while ps.ipos < ps.ib.n {
                let r = usize::from(ps.ipos);
                if !batch_active(&ps.ib, r) {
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

unsafe fn peers_of(ps: &mut CPartSort) -> Result<(), SiftError> {
    let (n_ord, n) = (ps.spec.n_ord as usize, ps.n as usize);
    unsafe {
        for k in 0..n_ord {
            let mut no = 0i64;
            let key = *ps.spec.ord.add(k);
            let slot = key.slot as usize;
            let peer_k = *ps.peer.add(k);
            for i in 0..n {
                check_interrupts()?;
                if i > 0 {
                    let a = *ps.perm.add(i - 1) as usize;
                    let b = *ps.perm.add(i) as usize;
                    let c = &ps.col[slot];
                    let (sa, sb) = (*c.valid.add(a), *c.valid.add(b));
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
                *peer_k.add(i) = no;
            }
        }
    }
    Ok(())
}

fn seal_column(ps: &mut CPartSort, c: usize, m: u16) {
    unsafe {
        let valid = (&mut *ps
            .ovalid
            .add(c)
            .cast::<core::mem::MaybeUninit<[u64; VEC_WORDS]>>())
            .write([0; VEC_WORDS]);
        let nan = (&mut *ps
            .onan
            .add(c)
            .cast::<core::mem::MaybeUninit<[u64; VEC_WORDS]>>())
            .write([0; VEC_WORDS]);
        let mut has_nan = false;
        let states = sift_pg_base::guard::opt_slice(ps.ostate[c], m as usize);
        for (i, &st) in states.iter().enumerate() {
            if st == SIFT_CELL_STATE_VALUE {
                valid[i >> 6] |= 1u64 << (i & 63);
            } else if st == SIFT_CELL_STATE_NAN {
                nan[i >> 6] |= 1u64 << (i & 63);
                has_nan = true;
            }
        }
        let mut v = CSiftVec {
            data: (*ps.obuf.add(c)).cast(),
            valid: valid.as_mut_ptr(),
            ..Default::default()
        };
        v.nan = if has_nan {
            nan.as_mut_ptr()
        } else {
            ptr::null_mut()
        };
        v.len = m;
        v.all_valid = false;
        v.dense = true;
        v.r#type = ps.col[c].r#type;
        v.scale = ps.spec.scale[c];
        *ps.ovec.add(c) = v;
    }
}

unsafe fn synthetic_column(ps: &mut CPartSort, slot: usize, m: u16, peers: *const i64) {
    unsafe {
        let out = (*ps.obuf.add(slot)).cast::<i64>();
        for i in 0..(m as usize) {
            *out.add(i) = if peers.is_null() {
                ps.part_no
            } else {
                *peers.add(i)
            };
        }
        let mut v = CSiftVec {
            data: out.cast(),
            valid: ptr::null_mut(),
            len: m,
            all_valid: true,
            dense: true,
            ..Default::default()
        };
        v.r#type = SVEC_I64;
        *ps.ovec.add(slot) = v;
    }
}

fn memory_batch(ps: &mut CPartSort) -> u16 {
    let m = (ps.n - ps.opos).min(VEC_LEN as u32) as u16;
    let (nc, no, opos) = (
        ps.spec.ncols as usize,
        ps.spec.n_ord as usize,
        ps.opos as usize,
    );
    unsafe {
        for c in 0..nc {
            let esz = ps.col[c].esz;
            let src_data = ps.col[c].data;
            let src_valid = ps.col[c].valid;
            let dst_data = *ps.obuf.add(c);
            let dst_state = ps.ostate[c];
            for i in 0..(m as usize) {
                let row = *ps.perm.add(opos + i) as usize;
                ptr::copy_nonoverlapping(src_data.add(row * esz), dst_data.add(i * esz), esz);
                *dst_state.add(i) = *src_valid.add(row);
            }
            seal_column(ps, c, m);
        }
        for k in 0..no {
            let slot = nc + 1 + k;
            synthetic_column(ps, slot, m, (*ps.peer.add(k)).add(opos));
        }
        for i in 0..(m as usize) {
            ps.otag[i] = *ps.tag.add(*ps.perm.add(opos + i) as usize);
        }
        ps.opos += u32::from(m);
    }
    m
}

unsafe fn spill_batch(ps: &mut CPartSort) -> Result<u16, SiftError> {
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
        for c in 0..nc {
            o.col[c] = *ps.obuf.add(c);
            o.state[c] = ps.ostate[c];
        }
        for k in 0..no {
            *o.peer.add(k) = (*ps.speer.add(k)).as_mut_ptr();
        }
        let mut m = 0u16;
        sift_r3_ps_spill_read(ps.sp.cast(), VEC_LEN as u16, &mut o, &mut m)?;
        for c in 0..nc {
            seal_column(ps, c, m);
        }
        for k in 0..no {
            synthetic_column(ps, nc + 1 + k, m, (*ps.speer.add(k)).as_ptr());
        }
        Ok(m)
    }
}

unsafe fn ps_next_inner(ps: &mut CPartSort, out: *mut CSiftAggBatch) -> Result<bool, SiftError> {
    unsafe {
        let m = loop {
            if !ps.sp.is_null() {
                let m = spill_batch(ps)?;
                if m > 0 {
                    break m;
                }
                sift_r3_ps_spill_end(ps.sp.cast());
                ps.sp = ptr::null_mut();
                ps.n = 0;
                ps.opos = 0;
            } else if ps.opos < ps.n {
                break memory_batch(ps);
            }
            if !fill_partition(ps)? {
                return Ok(false);
            }
            if !ps.sp.is_null() {
                sift_r3_ps_spill_sort(ps.sp.cast())?;
            } else {
                sort_rows(ps)?;
                peers_of(ps)?;
            }
            ps.part_no += 1;
            ps.opos = 0;
        };
        let part_slot = ps.spec.ncols as usize;
        synthetic_column(ps, part_slot, m, ptr::null());
        *out = CSiftAggBatch {
            n: m,
            col: ps.ovec,
            masks: ptr::null(),
            mask: ptr::null(),
            tag: ps.otag.as_ptr(),
            raises: ptr::null(),
        };
        Ok(true)
    }
}

pub unsafe extern "C" fn sift_rs_ps_next(
    ps_ptr: *mut CPartSort,
    out: *mut CSiftAggBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            ps_next_inner(&mut *ps_ptr, out).map(|got| *got_out = got),
            err,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ps_close(ps_ptr: *mut CPartSort) {
    unsafe {
        let ps = &mut *ps_ptr;
        sift_r3_ps_src_close(ps.in_src);
        if !ps.sp.is_null() {
            sift_r3_ps_spill_end(ps.sp.cast());
        }
        release_chunks(ps);
        sift_r3_mcxt_delete(ps.bcx);
        sift_r3_mcxt_delete(ps.part_mem);
        let (nc, no) = (ps.spec.ncols as usize, ps.spec.n_ord as usize);
        if ps.cap > 0 {
            for col in ps.col.iter().take(nc) {
                sift_host_free(col.data);
                sift_host_free(col.valid);
            }
            sift_host_free(ps.tag);
            sift_host_free(ps.perm);
            for k in 0..no {
                sift_host_free(*ps.peer.add(k));
            }
        }
        for i in 0..(nc + 1 + no) {
            sift_host_free(*ps.obuf.add(i));
        }
        sift_host_free(ps.spill_peer);
        sift_host_free(ps.speer);
        sift_host_free(ps.peer);
        sift_host_free(ps.ovec);
        sift_host_free(ps.obuf);
        sift_host_free(ps.ovalid);
        sift_host_free(ps.onan);
        for &st in ps.ostate.iter().take(nc) {
            sift_host_free(st);
        }
        sift_host_free(ps_ptr);
    }
}

pub(crate) unsafe fn sift_win_partsort_open(
    cx: *mut HostMemCtx,
    in_src: *mut CSiftAggSource,
    spec: *const CSiftWinPsSpec,
) -> Result<*mut CSiftAggSource, SiftError> {
    unsafe {
        let sp = &*spec;
        if sp.ncols as usize > SIFT_AGG_MAX_COLS {
            return Err(SiftError::invariant("window: too many columns to sort"));
        }
        let alloc =
            |bytes: usize, align, zero| crate::abi::vec::allocate(cx, bytes.max(1), align, zero);
        let ps = &mut *alloc(size_of::<CPartSort>(), 8, true)?.cast::<CPartSort>();
        ps.in_src = in_src;
        ps.cx = cx;
        ps.spec = *sp;
        let (nc, no) = (sp.ncols as usize, sp.n_ord as usize);
        let nout = nc + 1 + no;
        ps.spill_peer = alloc(no * size_of::<*mut i64>(), 8, false)?.cast();
        ps.speer = alloc(no * size_of::<[i64; VEC_LEN]>(), 8, false)?.cast();
        ps.peer = alloc(no * size_of::<*mut i64>(), 8, true)?.cast();
        ps.ovec = alloc(nout * size_of::<CSiftVec>(), 8, false)?.cast();
        ps.obuf = alloc(nout * size_of::<*mut u8>(), 8, false)?.cast();
        ps.ovalid = alloc(nout * size_of::<[u64; VEC_WORDS]>(), 8, false)?.cast();
        ps.onan = alloc(nout * size_of::<[u64; VEC_WORDS]>(), 8, false)?.cast();
        ps.row_bytes = 8 + 4 + 8 * (no as u64);
        ps.bcx = create_allocset(cx, 2)?;
        ps.part_mem = create_allocset(cx, 3)?;
        for c in 0..nc {
            let ct = sp.r#type[c];
            if !sift_win_ps_type_ok(ct) {
                return Err(SiftError::invariant(
                    "window: a column of a type the partition sort does not hold",
                ));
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
                (ps.col[c].typlen, ps.col[c].typbyval, ps.col[c].cmp_fn) = (tl, bv, cf.cast());
                ps.col[c].cmp_set = !ps.col[c].cmp_fn.is_null();
            }
            ps.ostate[c] = alloc(VEC_LEN, 1, true)?.cast();
            ps.row_bytes += (esz as u64) + 1;
        }
        for i in 0..nout {
            let esz = if i < nc { ps.col[i].esz } else { 8 };
            *ps.obuf.add(i) = alloc(esz * VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false)?.cast();
        }
        sift_r3_ps_vtable(&mut ps.src.next, &mut ps.src.fetch, &mut ps.src.close);
        ps.src.skip = None;
        Ok(&raw mut ps.src)
    }
}
