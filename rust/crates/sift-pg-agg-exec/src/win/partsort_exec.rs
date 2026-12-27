//! Live C-ABI replacement for `src/agg/win/partsort.c` — partition buffering,
//! sorting, compaction, spill handoff, batch emission, open, and close.

use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::spill::rows_abi::SIFT_VEC_ALIGN;
use crate::spill::rows_abi::SIFT_VEC_PAD;
use core::cell::Cell;
use core::cmp::Ordering;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::float::f8_cmp;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::abi::vec::{
    CSiftStrView, SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::common::{alloc_pg_bytes, set_err};
use crate::shared::exec_abi_vec::CSiftVec;

use crate::win::partsort::{
    CPartSort, CSiftAggBatch, CSiftAggSource, CSiftWinPsSpec, CSiftWinSpillOut, PS_MIN_CAP, PsCol,
    SIFT_CELL_STATE_NAN, SIFT_CELL_STATE_NULL, SIFT_CELL_STATE_VALUE, arena_copy, cell_cmp,
    free_chunks, key_cmp, release_chunks, resize, sift_r3_datum_copy_in, sift_r3_datum_size,
    sift_r3_mcxt_create_allocset, sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_ps_datum_cmp,
    sift_r3_ps_init_datum_col, sift_r3_ps_spill_begin, sift_r3_ps_spill_end, sift_r3_ps_spill_put,
    sift_r3_ps_spill_read, sift_r3_ps_spill_sort, sift_r3_ps_src_close, sift_r3_ps_src_next,
    sift_r3_ps_vtable, sift_win_ps_elem_size, sift_win_ps_type_ok, sv_cmp,
};

#[inline]
unsafe fn vec_state_at(v: &CSiftVec, r: usize) -> u8 {
    // SAFETY: checks `v.nan` and `v.valid` bitmaps at `r`.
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
        // SAFETY: `b.mask` covers `r >> 6`.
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

unsafe fn same_partition(
    ps: &CPartSort,
    r: usize,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let np = ps.spec.n_part as usize;
    // SAFETY: compares partition columns of input row `r` with held row 0.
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
                    if *v.data.cast::<i32>().add(r) != *c.data.cast::<i32>() {
                        return Ok(false);
                    }
                }
                SVEC_F64 => {
                    if f8_cmp(*v.data.cast::<f64>().add(r), *c.data.cast::<f64>()) != 0 {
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
                    if sv_cmp(a, b, c.collid, err)? != 0 {
                        return Ok(false);
                    }
                }
                SVEC_DATUM => {
                    let a = *v.data.cast::<u64>().add(r);
                    let b = *c.data.cast::<u64>();
                    let mut cmp = 0i32;
                    let res = sift_r3_ps_datum_cmp(c.cmp_fn, c.collid, a, b, &mut cmp, err);
                    if !res.is_ok() {
                        return Err(res);
                    }
                    if cmp != 0 {
                        return Ok(false);
                    }
                }
                _ => {
                    if *v.data.cast::<i64>().add(r) != *c.data.cast::<i64>() {
                        return Ok(false);
                    }
                }
            }
        }
    }
    Ok(true)
}

unsafe fn put_batch_row(ps: &mut CPartSort, r: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let mut state = [0u8; SIFT_AGG_MAX_COLS];
    let mut cell = [ptr::null::<u8>(); SIFT_AGG_MAX_COLS];
    let nc = ps.spec.ncols as usize;
    // SAFETY: extracts cell pointers and sends to `sift_win_spill_put`.
    unsafe {
        for c in 0..nc {
            let v = &*ps.ib.col.add(c);
            state[c] = vec_state_at(v, r);
            cell[c] = v.data.cast::<u8>().add(r * ps.col[c].esz);
        }
        let tag = if !ps.ib.tag.is_null() {
            *ps.ib.tag.add(r)
        } else {
            0
        };
        sift_r3_ps_spill_put(ps.sp, tag, state.as_ptr(), cell.as_ptr(), err)
    }
}

unsafe fn put_held_row(ps: &mut CPartSort, i: usize, err: *mut SiftErrBuf) -> SiftStatus {
    let mut state = [0u8; SIFT_AGG_MAX_COLS];
    let mut cell = [ptr::null::<u8>(); SIFT_AGG_MAX_COLS];
    let nc = ps.spec.ncols as usize;
    // SAFETY: extracts held row `i` cells and sends to `sift_win_spill_put`.
    unsafe {
        for c in 0..nc {
            state[c] = *ps.col[c].valid.add(i);
            cell[c] = ps.col[c].data.add(i * ps.col[c].esz);
        }
        sift_r3_ps_spill_put(ps.sp, *ps.tag.add(i), state.as_ptr(), cell.as_ptr(), err)
    }
}

unsafe fn retain(ps: &mut CPartSort, take: &[u8], err: *mut SiftErrBuf) -> SiftStatus {
    let old = ps.chunks;
    let nc = ps.spec.ncols as usize;
    let mut o = 0usize;
    let mut strings = 0u64;
    ps.chunks = ptr::null_mut();
    // SAFETY: compacts retained rows in-place and re-copies long strings into fresh chunks.
    unsafe {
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
                        let mut copied = ptr::null();
                        let st = arena_copy(ps, sv.u.ptr.cast(), sv.len, &mut copied, err);
                        if !st.is_ok() {
                            free_chunks(old);
                            return st;
                        }
                        sv.u.ptr = copied.cast();
                        strings += u64::from(sv.len);
                    }
                } else if ct == SVEC_DATUM && !byval && vstate == SIFT_CELL_STATE_VALUE {
                    let d = *data.cast::<u64>().add(o);
                    let mut sz = 0usize;
                    let st = sift_r3_datum_size(d, byval, typlen, &mut sz, err);
                    if !st.is_ok() {
                        free_chunks(old);
                        return st;
                    }
                    strings += sz as u64;
                }
            }
            *ps.tag.add(o) = *ps.tag.add(i);
            o += 1;
        }
        free_chunks(old);
        ps.bytes = ps.row_bytes * (o as u64) + strings;
        ps.n = o as u32;
    }
    SiftStatus::Ok
}

unsafe fn start_spill(ps: &mut CPartSort, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: transitions partition from memory into `SiftWinSpill`.
    unsafe {
        let take = alloc_pg_bytes(ps.cx, ps.n as usize, 1, true, err).cast::<u8>();
        if take.is_null() {
            return SiftStatus::ErrOom;
        }
        let st = sift_r3_ps_spill_begin(ps.cx, &ps.spec, ps.spec.max_bytes, &mut ps.sp, err);
        if !st.is_ok() {
            sift_host_free(take.cast());
            return st;
        }
        for i in 0..(ps.n as usize) {
            let st = sift_host_check_interrupts(err);
            if !st.is_ok() {
                sift_host_free(take.cast());
                return st;
            }
            let st = put_held_row(ps, i, err);
            if !st.is_ok() {
                sift_host_free(take.cast());
                return st;
            }
        }
        let selected = slice::from_raw_parts_mut(take, ps.n as usize);
        selected[0] = 1;
        let st = retain(ps, selected, err);
        sift_host_free(take.cast());
        if !st.is_ok() {
            return st;
        }
        if ps.cap > PS_MIN_CAP {
            return resize(ps, PS_MIN_CAP, err);
        }
    }
    SiftStatus::Ok
}

unsafe fn add_row(ps: &mut CPartSort, r: usize, err: *mut SiftErrBuf) -> SiftStatus {
    if !ps.sp.is_null() {
        // SAFETY: already spilling, forward directly.
        return unsafe { put_batch_row(ps, r, err) };
    }
    let i = ps.n;
    if i + 1 > ps.cap {
        let mut cap = ps.cap.max(PS_MIN_CAP);
        while cap < i + 1 {
            cap *= 2;
        }
        // SAFETY: grows backing arrays.
        let st = unsafe { resize(ps, cap, err) };
        if !st.is_ok() {
            return st;
        }
    }
    let idx = i as usize;
    let nc = ps.spec.ncols as usize;
    // SAFETY: copies row `r` of input batch into column arrays at `idx`.
    unsafe {
        for c in 0..nc {
            let v = &*ps.ib.col.add(c);
            let (ct, esz, byval, typlen, data, valid) = {
                let pc = &ps.col[c];
                (pc.r#type, pc.esz, pc.typbyval, pc.typlen, pc.data, pc.valid)
            };
            let state = vec_state_at(v, r);
            *valid.add(idx) = state;
            ptr::write_bytes(data.add(idx * esz), 0, esz);
            if state != SIFT_CELL_STATE_VALUE {
                continue;
            }
            if ct == SVEC_DATUM && !byval {
                let d_in = *v.data.cast::<u64>().add(r);
                let mut copied = 0u64;
                let st = sift_r3_datum_copy_in(ps.part_mem, d_in, byval, typlen, &mut copied, err);
                if !st.is_ok() {
                    return st;
                }
                *data.cast::<u64>().add(idx) = copied;
                let mut sz = 0usize;
                let st = sift_r3_datum_size(copied, byval, typlen, &mut sz, err);
                if !st.is_ok() {
                    return st;
                }
                ps.bytes += sz as u64;
                continue;
            }
            ptr::copy_nonoverlapping(v.data.cast::<u8>().add(r * esz), data.add(idx * esz), esz);
            if ct == SVEC_STRVIEW {
                let sv = &mut *data.cast::<CSiftStrView>().add(idx);
                if sv.len > 12 {
                    let mut copied = ptr::null();
                    let st = arena_copy(ps, sv.u.ptr.cast(), sv.len, &mut copied, err);
                    if !st.is_ok() {
                        return st;
                    }
                    sv.u.ptr = copied.cast();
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
    }
    SiftStatus::Ok
}

unsafe fn sort_rows(ps: &mut CPartSort, err: *mut SiftErrBuf) -> SiftStatus {
    let n = ps.n as usize;
    // SAFETY: fills `perm[0..n]` and sorts indices by order keys (tie-broken by index).
    unsafe {
        let perm = core::slice::from_raw_parts_mut(ps.perm, n);
        for (i, slot) in perm.iter_mut().enumerate() {
            *slot = i as u32;
        }
        if ps.spec.n_ord > 0 && n > 1 {
            let err_st = Cell::new(SiftStatus::Ok);
            let ps_ref: &CPartSort = &*(ps as *const CPartSort);
            let n_ord = ps_ref.spec.n_ord as usize;
            perm.sort_by(|&a, &b| {
                if !err_st.get().is_ok() {
                    return Ordering::Equal;
                }
                for k in 0..n_ord {
                    let key = &*ps_ref.spec.ord.add(k);
                    match key_cmp(ps_ref, key, a as usize, b as usize, err) {
                        Ok(0) => {}
                        Ok(c) => {
                            return if c < 0 {
                                Ordering::Less
                            } else {
                                Ordering::Greater
                            };
                        }
                        Err(st) => {
                            err_st.set(st);
                            return Ordering::Equal;
                        }
                    }
                }
                a.cmp(&b)
            });
            let st = err_st.get();
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

unsafe fn compact(ps: &mut CPartSort, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: retains top `spec.keep` rows in input order.
    unsafe {
        let take = alloc_pg_bytes(ps.cx, ps.n as usize, 1, true, err).cast::<u8>();
        if take.is_null() {
            return SiftStatus::ErrOom;
        }
        let st = sort_rows(ps, err);
        if !st.is_ok() {
            sift_host_free(take.cast());
            return st;
        }
        let selected = slice::from_raw_parts_mut(take, ps.n as usize);
        for &row in slice::from_raw_parts(ps.perm, ps.spec.keep as usize) {
            selected[row as usize] = 1;
        }
        let st = retain(ps, selected, err);
        sift_host_free(take.cast());
        st
    }
}

unsafe fn limit_partition(ps: &mut CPartSort, err: *mut SiftErrBuf) -> SiftStatus {
    if !ps.sp.is_null() {
        return SiftStatus::Ok;
    }
    let keep = ps.spec.keep;
    let pressure = over_budget(ps);
    if keep > 0
        && u64::from(ps.n) > keep
        && ((ps.n >= 4096 && u64::from(ps.n / 2) >= keep) || pressure)
    {
        // SAFETY: compacts held rows to `keep`.
        let st = unsafe { compact(ps, err) };
        if !st.is_ok() {
            return st;
        }
        if !pressure
            || (ps.bytes <= ps.spec.max_bytes / 2 && !arrays_full(ps) && ps.n <= ps.cap / 2)
        {
            return SiftStatus::Ok;
        }
    }
    if pressure {
        // SAFETY: spills partition.
        return unsafe { start_spill(ps, err) };
    }
    SiftStatus::Ok
}

unsafe fn fill_partition(
    ps: &mut CPartSort,
    got_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ps.n = 0;
    ps.bytes = 0;
    // SAFETY: releases previous partition strings.
    unsafe { release_chunks(ps) };
    loop {
        // SAFETY: checks interrupts.
        let st = unsafe { sift_host_check_interrupts(err) };
        if !st.is_ok() {
            return st;
        }
        if !ps.ib_live || ps.ipos >= ps.ib.n {
            let mut got = false;
            if !ps.eof {
                // SAFETY: pulls next batch from upstream source via trampoline.
                let st = unsafe { sift_r3_ps_src_next(ps.in_src, &mut ps.ib, &mut got, err) };
                if !st.is_ok() {
                    return st;
                }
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
            if ps.n > 0 {
                // SAFETY: compares partition keys of `r` with held row 0.
                match unsafe { same_partition(ps, r, err) } {
                    Ok(true) => {}
                    Ok(false) => {
                        *got_out = true;
                        return SiftStatus::Ok;
                    }
                    Err(st) => return st,
                }
            }
            // SAFETY: buffers row `r`.
            let st = unsafe { add_row(ps, r, err) };
            if !st.is_ok() {
                return st;
            }
            ps.ipos += 1;
            // SAFETY: checks memory/keep limit.
            let st = unsafe { limit_partition(ps, err) };
            if !st.is_ok() {
                return st;
            }
        }
    }
    *got_out = ps.n > 0;
    SiftStatus::Ok
}

unsafe fn peers_of(ps: &mut CPartSort, err: *mut SiftErrBuf) -> SiftStatus {
    let n_ord = ps.spec.n_ord as usize;
    let n = ps.n as usize;
    // SAFETY: assigns peer group numbers for each order column.
    unsafe {
        for k in 0..n_ord {
            let mut no = 0i64;
            let key = *ps.spec.ord.add(k);
            let slot = key.slot as usize;
            let peer_k = *ps.peer.add(k);
            for i in 0..n {
                let st = sift_host_check_interrupts(err);
                if !st.is_ok() {
                    return st;
                }
                if i > 0 {
                    let a = *ps.perm.add(i - 1) as usize;
                    let b = *ps.perm.add(i) as usize;
                    let c = &ps.col[slot];
                    let sa = *c.valid.add(a);
                    let sb = *c.valid.add(b);
                    let differs = if sa != sb {
                        true
                    } else if sa == SIFT_CELL_STATE_VALUE {
                        match cell_cmp(c, a, b, key.collid, err) {
                            Ok(cmp) => cmp != 0,
                            Err(st) => return st,
                        }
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
    SiftStatus::Ok
}

unsafe fn seal_column(ps: &mut CPartSort, c: usize, m: u16) {
    // SAFETY: builds `ovalid`/`onan` bitmaps and `ovec[c]` for `m` rows.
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
        let mut v: CSiftVec = core::mem::zeroed();
        v.data = (*ps.obuf.add(c)).cast();
        v.valid = valid.as_mut_ptr();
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
    // SAFETY: fills synthetic partition/peer-number `SVEC_I64` column.
    unsafe {
        let out = (*ps.obuf.add(slot)).cast::<i64>();
        for i in 0..(m as usize) {
            *out.add(i) = if peers.is_null() {
                ps.part_no
            } else {
                *peers.add(i)
            };
        }
        let mut v: CSiftVec = core::mem::zeroed();
        v.data = out.cast();
        v.valid = ptr::null_mut();
        v.len = m;
        v.all_valid = true;
        v.dense = true;
        v.r#type = SVEC_I64;
        *ps.ovec.add(slot) = v;
    }
}

unsafe fn memory_batch(ps: &mut CPartSort) -> u16 {
    let m = (ps.n - ps.opos).min(VEC_LEN as u32) as u16;
    let nc = ps.spec.ncols as usize;
    let no = ps.spec.n_ord as usize;
    let opos = ps.opos as usize;
    // SAFETY: gathers `m` sorted rows from memory into output vectors.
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

unsafe fn spill_batch(ps: &mut CPartSort, m_out: &mut u16, err: *mut SiftErrBuf) -> SiftStatus {
    let nc = ps.spec.ncols as usize;
    let no = ps.spec.n_ord as usize;
    // SAFETY: reads up to `VEC_LEN` sorted rows from `SiftWinSpill`.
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
        let st = sift_r3_ps_spill_read(ps.sp, VEC_LEN as u16, &mut o, &mut m, err);
        if !st.is_ok() {
            return st;
        }
        for c in 0..nc {
            seal_column(ps, c, m);
        }
        for k in 0..no {
            synthetic_column(ps, nc + 1 + k, m, (*ps.speer.add(k)).as_ptr());
        }
        *m_out = m;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `PartSort.src.next`.
///
/// # Safety
/// `ps_ptr`, `out`, `got_out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ps_next(
    ps_ptr: *mut CPartSort,
    out: *mut CSiftAggBatch,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ps_ptr` is a live `CPartSort`.
    let ps = unsafe { &mut *ps_ptr };
    let m = loop {
        if !ps.sp.is_null() {
            let mut m = 0u16;
            // SAFETY: reads batch from spill.
            let st = unsafe { spill_batch(ps, &mut m, err) };
            if !st.is_ok() {
                return st;
            }
            if m > 0 {
                break m;
            }
            // SAFETY: ends finished spill.
            unsafe { sift_r3_ps_spill_end(ps.sp) };
            ps.sp = ptr::null_mut();
            ps.n = 0;
            ps.opos = 0;
        } else if ps.opos < ps.n {
            // SAFETY: reads batch from memory.
            break unsafe { memory_batch(ps) };
        }
        let mut has_part = false;
        // SAFETY: fills next partition.
        let st = unsafe { fill_partition(ps, &mut has_part, err) };
        if !st.is_ok() {
            return st;
        }
        if !has_part {
            // SAFETY: `got_out` is valid.
            unsafe { *got_out = false };
            return SiftStatus::Ok;
        }
        if !ps.sp.is_null() {
            // SAFETY: sorts spilled partition.
            let st = unsafe { sift_r3_ps_spill_sort(ps.sp, err) };
            if !st.is_ok() {
                return st;
            }
        } else {
            // SAFETY: sorts in-memory partition and computes peers.
            let st = unsafe { sort_rows(ps, err) };
            if !st.is_ok() {
                return st;
            }
            // SAFETY: computes peers.
            let st = unsafe { peers_of(ps, err) };
            if !st.is_ok() {
                return st;
            }
        }
        ps.part_no += 1;
        ps.opos = 0;
    };
    let part_slot = ps.spec.ncols as usize;
    // SAFETY: populates synthetic partition column and output batch.
    unsafe {
        synthetic_column(ps, part_slot, m, ptr::null());
        *out = CSiftAggBatch {
            n: m,
            col: ps.ovec,
            masks: ptr::null(),
            mask: ptr::null(),
            tag: ps.otag.as_ptr(),
            raises: ptr::null(),
        };
        *got_out = true;
    }
    SiftStatus::Ok
}

/// Closes `PartSort` and frees all owned resources.
///
/// # Safety
/// `ps_ptr` must be a live `CPartSort`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_ps_close(ps_ptr: *mut CPartSort) {
    // SAFETY: releases upstream source, spill, contexts, and allocations.
    unsafe {
        let ps = &mut *ps_ptr;
        sift_r3_ps_src_close(ps.in_src);
        if !ps.sp.is_null() {
            sift_r3_ps_spill_end(ps.sp);
        }
        release_chunks(ps);
        sift_r3_mcxt_delete(ps.bcx);
        sift_r3_mcxt_delete(ps.part_mem);
        let nc = ps.spec.ncols as usize;
        let no = ps.spec.n_ord as usize;
        if ps.cap > 0 {
            for c in 0..nc {
                sift_host_free(ps.col[c].data.cast());
                sift_host_free(ps.col[c].valid.cast());
            }
            sift_host_free(ps.tag.cast());
            sift_host_free(ps.perm.cast());
            for k in 0..no {
                sift_host_free((*ps.peer.add(k)).cast());
            }
        }
        for i in 0..(nc + 1 + no) {
            sift_host_free((*ps.obuf.add(i)).cast());
        }
        sift_host_free(ps.spill_peer.cast());
        sift_host_free(ps.speer.cast());
        sift_host_free(ps.peer.cast());
        sift_host_free(ps.ovec.cast());
        sift_host_free(ps.obuf.cast());
        sift_host_free(ps.ovalid.cast());
        sift_host_free(ps.onan.cast());
        for c in 0..nc {
            sift_host_free(ps.ostate[c].cast());
        }
        sift_host_free(ps_ptr.cast());
    }
}

/// Rust entrypoint for `sift_win_partsort_open`.
///
/// # Safety
/// `in_src`, `spec`, `out`, `err` must be valid pointers.
pub unsafe fn sift_rs_win_partsort_open(
    cx: *mut HostMemCtx,
    in_src: *mut CSiftAggSource,
    spec: *const CSiftWinPsSpec,
    out: *mut *mut CSiftAggSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates and initializes `CPartSort` in `cx`.
    unsafe {
        let sp = &*spec;
        if sp.ncols as usize > SIFT_AGG_MAX_COLS {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "window: too many columns to sort",
            );
            return SiftStatus::ErrInvariant;
        }
        let ps_ptr = alloc_pg_bytes(cx, size_of::<CPartSort>(), 8, true, err).cast::<CPartSort>();
        if ps_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let ps = &mut *ps_ptr;
        ps.in_src = in_src;
        ps.cx = cx;
        ps.spec = *sp;
        let nc = sp.ncols as usize;
        let no = sp.n_ord as usize;
        let nout = nc + 1 + no;

        macro_rules! alloc_or_oom {
            ($bytes:expr, $align:expr, $zero:expr) => {{
                let p = alloc_pg_bytes(cx, $bytes, $align, $zero, err);
                if p.is_null() {
                    return SiftStatus::ErrOom;
                }
                p
            }};
        }

        ps.spill_peer = alloc_or_oom!(no * size_of::<*mut i64>(), 8, false).cast();
        ps.speer = alloc_or_oom!(no * size_of::<[i64; VEC_LEN]>(), 8, false).cast();
        ps.peer = alloc_or_oom!(no * size_of::<*mut i64>(), 8, true).cast();
        ps.ovec = alloc_or_oom!(nout * size_of::<CSiftVec>(), 8, false).cast();
        ps.obuf = alloc_or_oom!(nout * size_of::<*mut u8>(), 8, false).cast();
        ps.ovalid = alloc_or_oom!(nout * size_of::<[u64; VEC_WORDS]>(), 8, false).cast();
        ps.onan = alloc_or_oom!(nout * size_of::<[u64; VEC_WORDS]>(), 8, false).cast();
        ps.row_bytes = 8 + 4 + 8 * (no as u64);

        let st = sift_r3_mcxt_create_allocset(cx, 2, &mut ps.bcx, err);
        if !st.is_ok() {
            return st;
        }
        let st = sift_r3_mcxt_create_allocset(cx, 3, &mut ps.part_mem, err);
        if !st.is_ok() {
            return st;
        }

        for c in 0..nc {
            let ct = sp.r#type[c];
            if !sift_win_ps_type_ok(ct) {
                set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "window: a column of a type the partition sort does not hold",
                );
                return SiftStatus::ErrInvariant;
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
                let st = sift_r3_ps_init_datum_col(
                    cx,
                    sp.typid[c],
                    &mut ps.col[c].typlen,
                    &mut ps.col[c].typbyval,
                    &mut ps.col[c].cmp_fn,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                ps.col[c].cmp_set = !ps.col[c].cmp_fn.is_null();
            }
            ps.ostate[c] = alloc_or_oom!(VEC_LEN, 1, true).cast();
            ps.row_bytes += (esz as u64) + 1;
        }
        for i in 0..nout {
            let esz = if i < nc { ps.col[i].esz } else { 8 };
            *ps.obuf.add(i) =
                alloc_or_oom!(esz * VEC_LEN + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false).cast();
        }
        sift_r3_ps_vtable(&mut ps.src.next, &mut ps.src.fetch, &mut ps.src.close);
        ps.src.skip = None;
        *out = &mut ps.src;
    }
    SiftStatus::Ok
}
