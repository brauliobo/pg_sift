use crate::c::{sift_host_buffile_create_temp, sift_host_buffile_seek};
use crate::f2::consts::{EM_CHECK_STRIDE, EM_PART_MEM};
use crate::f2::cube::abi::{
    EmFrameInC, EmKeyC, EmPartFileC, EmSlotHdrC, SIFT_MEAS_ASIDE, SIFT_SCOPE_DIMS_CAP,
    SIFT_SCOPE_MEAS_CAP, SiftEntityMonthAccC, SiftScopeDictMapC, SiftScopeDimC, SiftScopeRowsFullC,
    StringInfoDataC, sift_f2a_buffile_close_slot, sift_f2a_em_add_row_map, sift_f2a_em_drop,
    sift_f2a_em_flush_frame, sift_f2a_em_get, sift_f2a_em_merge_slot, sift_f2a_em_rehash,
    sift_f2a_em_slot_add_row, sift_f2a_em_spill, sift_f2a_em_test_note_slot_cache_hit,
    sift_f2a_gran_source_caps, sift_f2a_gran_source_rows_direct,
};
use crate::f2::cube::common::{EM_HLL_M, em_min_rows};
use crate::f2::cube::dirty::{mm_any, mm_set, mm_test, mm_zero};
use crate::f2::cube::ent_month::em_slot_at;
use crate::f2::cube::extrema::{dim_key_checked, mm_popcount};
use crate::f2::cube::wire::{WireCurC, put_mm, put_u8, put_var, si_append, wire_unzig, wire_zig};
use crate::f2::cube::{palloc, pfree, regrow_in};
use crate::f2::preagg::distinct::fmix64;
use core::cmp::Ordering;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering as AtomicOrd};
use sift_abi::SiftStatus;
use sift_abi::pg::BLCKSZ;
#[inline]
pub(crate) const fn em_hash64(k: &EmKeyC) -> u64 {
    fmix64(k.entity_id as u64)
        ^ fmix64((((k.month_id as u32) as u64) << 1) | (k.is_excl as u64))
        ^ fmix64(k.part_id)
}
#[inline]
pub(crate) fn em_key_cmp(x: &EmKeyC, y: &EmKeyC) -> Ordering {
    x.entity_id
        .cmp(&y.entity_id)
        .then_with(|| x.month_id.cmp(&y.month_id))
        .then_with(|| x.is_excl.cmp(&y.is_excl))
        .then_with(|| x.part_id.cmp(&y.part_id))
}
#[inline]
fn em_mem_used(a: &SiftEntityMonthAccC) -> usize {
    let slot_width = a.slot_size + (a.ndim_all as usize) * size_of::<SiftScopeDimC>();
    (a.cap as usize) * slot_width
        + (a.ht_cap as usize) * size_of::<u32>()
        + a.dim_bytes
        + (a.nparts as usize) * EM_PART_MEM
}
#[inline]
fn em_cache_hit(a: &SiftEntityMonthAccC, k: &EmKeyC) -> *mut c_char {
    if a.last_valid
        && a.last_idx < a.n
        && a.last_key.entity_id == k.entity_id
        && a.last_key.month_id == k.month_id
        && a.last_key.is_excl == k.is_excl
        && a.last_key.part_id == k.part_id
    {
        unsafe { a.slots.add((a.last_idx as usize) * a.slot_size) }
    } else {
        ptr::null_mut()
    }
}
use crate::f2::cube::ent_month::{set_slot_dim_slot, slot_dim_slot};
#[inline]
pub(crate) unsafe fn sift_em_live(a: *const SiftEntityMonthAccC) -> bool {
    unsafe {
        if a.is_null() {
            return false;
        }
        let ar = &*a;
        if ar.sparse {
            return false;
        }
        if !ar.abort_flag.is_null() {
            let flag = &*ar.abort_flag.cast::<AtomicU32>();
            if flag.load(AtomicOrd::Relaxed) != 0 {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_rs_f2a_em_aborted(
    a: *mut SiftEntityMonthAccC,
    aborted_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::error::check_interrupts()?;
        let ar = &*a;
        if !ar.abort_flag.is_null() {
            let flag = &*ar.abort_flag.cast::<AtomicU32>();
            if flag.load(AtomicOrd::Relaxed) != 0 {
                sift_f2a_em_drop(a)?;
                *aborted_out = true;
                return Ok(());
            }
        }
        *aborted_out = false;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_part_open(
    a: *mut SiftEntityMonthAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        if ar.parted {
            return Ok(true);
        }
        if ar.nparts == 0 || ar.part_used + ar.part_bits > 32 {
            return Ok(false);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ar.mcxt);
        ar.parts
            .fill_with(sift_pg_base::zero::FromZeros::new_zeroed);
        ar.parted = true;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for p in 0..(ar.nparts as usize) {
            let mut f = ptr::null_mut();
            status = crate::call_host_ptr(|err| sift_host_buffile_create_temp(false, &mut f, err));
            if status.is_err() {
                break;
            }
            let data = palloc(1024, false).cast::<c_char>();
            sift_pg_base::guard::write_opt(data, 0);
            ar.parts[p] = EmPartFileC {
                f,
                n: 0,
                frame: StringInfoDataC {
                    data,
                    len: 0,
                    maxlen: 1024,
                    cursor: 0,
                },
                used: ar.part_used + ar.part_bits,
                pad: 0,
            };
        }
        drop(_mcxt);
        status?;
        Ok(true)
    }
}
unsafe fn em_part_row(
    a: &mut SiftEntityMonthAccC,
    k: &EmKeyC,
    r: &crate::f2::cube::abi::SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut valid = mm_zero();
        let mut skip = mm_zero();
        let mut dims = 0u8;
        let mut flags = k.is_excl & 1;
        let mut ts = 0i64;
        let mut values = [0i64; (SIFT_SCOPE_MEAS_CAP as usize) + SIFT_SCOPE_DIMS_CAP + 1];
        let mut n = 0usize;
        let h64 = em_hash64(k);
        let pidx = ((h64 >> (64 - a.parts[0].used)) as u32 & (a.nparts - 1)) as usize;
        let ri = row as usize;
        if k.part_id != 0 {
            flags |= 4;
            values[n] = k.part_id as i64;
            n += 1;
        }
        let has_t = !r.time.is_null()
            && (r.time_null.is_null() || {
                sift_pg_base::guard::opt_slice(r.time_null, r.n as usize)[ri] == 0
            });
        if has_t {
            flags |= 2;
            ts = sift_pg_base::guard::opt_slice(r.time, r.n as usize)[ri];
        }
        for m in 0..u32::from(a.shape.nmeas) {
            let mi = m as usize;
            let state = if r.meas_null[mi].is_null() {
                0
            } else {
                sift_pg_base::guard::opt_slice(r.meas_null[mi], r.n as usize)[ri]
            };
            if r.meas[mi].is_null() || state == SIFT_MEAS_ASIDE {
                mm_set(&mut skip, m);
            } else if state == 0 {
                mm_set(&mut valid, m);
                values[n] = sift_pg_base::guard::opt_slice(r.meas[mi], r.n as usize)[ri];
                n += 1;
            }
        }
        for d in 0..u32::from(a.shape.ndims) {
            let di = d as usize;
            if !r.dim[di].is_null() {
                dims |= 1u8 << d;
                let raw_v = sift_pg_base::guard::opt_slice(r.dim[di], r.n as usize)[ri];
                let dk = dim_key_checked(map, d, raw_v)?;
                values[n] = dk;
                n += 1;
            }
        }
        if mm_any(skip) {
            flags |= 8;
        }
        if dims != 0 {
            flags |= 16;
        }
        let pf = &mut a.parts[pidx];
        let est_len = 72usize + n * 8;
        if (pf.frame.len as usize) + est_len >= BLCKSZ {
            sift_f2a_em_flush_frame(pf.f, &mut pf.frame)?;
        }
        let mut enc = Vec::with_capacity(est_len);
        put_u8(&mut enc, flags);
        put_var(&mut enc, wire_zig(k.entity_id));
        put_var(&mut enc, wire_zig(i64::from(k.month_id)));
        put_mm(&mut enc, valid, u32::from(a.shape.nmeas));
        if mm_any(skip) {
            put_mm(&mut enc, skip, u32::from(a.shape.nmeas));
        }
        if dims != 0 {
            put_u8(&mut enc, dims);
        }
        if (flags & 2) != 0 {
            enc.extend_from_slice(&ts.to_ne_bytes());
        }
        for &v in &values[..n] {
            enc.extend_from_slice(&v.to_ne_bytes());
        }
        si_append(ptr::from_mut(&mut pf.frame).cast(), &enc)?;
        pf.n += 1;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_em_add_row_key(
    a: *mut SiftEntityMonthAccC,
    k: &EmKeyC,
    r: *const crate::f2::cube::abi::SiftScopeRowsC,
    row: u32,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ar, rr) = (&mut *a, &*r);
        let used = em_mem_used(ar);
        let mut key = *k;
        if ar.drop_part_id {
            key.part_id = 0;
        }
        if used <= ar.budget {
            let slot = em_cache_hit(ar, &key);
            if !slot.is_null() {
                sift_f2a_em_test_note_slot_cache_hit();
                return sift_f2a_em_slot_add_row(a, slot, r, row, map);
            }
        }
        if ar.n > 0 && used > ar.budget {
            let must_spill = if used > ar.budget + ar.budget / 4 {
                true
            } else {
                let opened = sift_rs_f2a_em_part_open(a)?;
                !opened
            };
            if must_spill {
                sift_f2a_em_spill(a)?;
            }
        }
        if ar.drop_part_id {
            key.part_id = 0;
        }
        let mut slot = ptr::null_mut();
        sift_f2a_em_get(a, key, true, &mut slot)?;
        if !slot.is_null() {
            return sift_f2a_em_slot_add_row(a, slot, r, row, map);
        }
        if ar.parted {
            if ar.drop_part_id {
                key.part_id = 0;
            }
            return em_part_row(ar, &key, rr, row, map);
        }
        Ok(())
    }
}
pub unsafe fn sift_em_hll_estimate(hll: *const u8) -> f64 {
    let m = EM_HLL_M as f64;
    let alpha = 0.7213 / (1.0 + 1.079 / m);
    let mut inv = 0.0f64;
    let mut zeros = 0u32;
    let s = unsafe { sift_pg_base::guard::opt_slice(hll, EM_HLL_M) };
    for &b in s {
        inv += 2.0f64.powi(-(i32::from(b)));
        if b == 0 {
            zeros += 1;
        }
    }
    let est = alpha * m * m / inv;
    if est <= 2.5 * m && zeros > 0 {
        m * (m / f64::from(zeros)).ln()
    } else {
        est
    }
}
pub unsafe fn sift_rs_f2a_em_collapse_parts(
    a: *mut SiftEntityMonthAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let ar = { &mut *a };
        if ar.drop_part_id || ar.nparts_seen < 2 || ar.max_entries == u32::MAX {
            return Ok(false);
        }
        let est = sift_em_hll_estimate(ar.global_hll.as_ptr());
        if est > f64::from(ar.max_entries) + f64::from(ar.max_entries / 4) {
            return Ok(false);
        }
        ar.drop_part_id = true;
        ar.cur_part_id = 0;
        ar.hll = ar.global_hll;
        ar.last_valid = false;
        if ar.n > 0 {
            let n = ar.n as usize;
            let ssz = ar.slot_size;
            for i in 0..n {
                (&mut *em_slot_at(ar, i as u32).cast::<EmSlotHdrC>())
                    .k
                    .part_id = 0;
            }
            crate::f2::cube::ent_month::spill::sort_slots_by_key(ar);
            let mut out = 0usize;
            for i in 0..n {
                let cur = em_slot_at(ar, i as u32);
                let same = out > 0 && {
                    let prev = &(&*em_slot_at(ar, (out - 1) as u32).cast::<EmSlotHdrC>()).k;
                    let curk = &(&*cur.cast::<EmSlotHdrC>()).k;
                    em_key_cmp(prev, curk) == Ordering::Equal
                };
                if same {
                    let prev = em_slot_at(ar, (out - 1) as u32);
                    sift_f2a_em_merge_slot(ar, prev, cur)?;
                } else {
                    if out != i {
                        sift_pg_base::guard::copy_opt(
                            cur.cast::<u8>(),
                            ar.slots.add(out * ssz).cast::<u8>(),
                            ssz,
                        );
                    }
                    out += 1;
                }
            }
            if !ar.slot_dims.is_null() {
                let ndim = ar.ndim_all as usize;
                let mut owner = vec![0u32; ar.cap as usize];
                for j in 0..out {
                    let ds = slot_dim_slot(&*em_slot_at(ar, j as u32).cast::<EmSlotHdrC>());
                    owner[ds as usize] = (j + 1) as u32;
                }
                let zero_dim = SiftScopeDimC {
                    ngroups: 0,
                    cap: 0,
                    overflow: false,
                    nk: 0,
                    unsorted: false,
                    ht: ptr::null_mut(),
                    ht_cap: 0,
                    groups: ptr::null_mut(),
                };
                for j in 0..out {
                    let hj = &mut *em_slot_at(ar, j as u32).cast::<EmSlotHdrC>();
                    let src = slot_dim_slot(hj) as usize;
                    if src == j {
                        continue;
                    }
                    if owner[j] != 0 {
                        let k = (owner[j] - 1) as usize;
                        let hk = &mut *em_slot_at(ar, k as u32).cast::<EmSlotHdrC>();
                        for d in 0..ndim {
                            let pj = ar.slot_dims.add(j * ndim + d);
                            let ps = ar.slot_dims.add(src * ndim + d);
                            ptr::swap(pj, ps);
                        }
                        set_slot_dim_slot(hk, src as u32);
                        owner[src] = (k + 1) as u32;
                    } else {
                        for d in 0..ndim {
                            core::ptr::copy(
                                ar.slot_dims.add(src * ndim + d),
                                ar.slot_dims.add(j * ndim + d),
                                1,
                            );
                            ar.slot_dims.add(src * ndim + d).write(zero_dim);
                        }
                        owner[src] = 0;
                    }
                    set_slot_dim_slot(hj, j as u32);
                    owner[j] = (j + 1) as u32;
                }
            }
            ar.n = out as u32;
            sift_f2a_em_rehash(ar, ar.ht_cap)?;
        }
        Ok(true)
    }
}
unsafe fn em_replay_row(
    a: *mut SiftEntityMonthAccC,
    in_f: &mut EmFrameInC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &*a;
        let mut c = WireCurC::from_raw(
            in_f.buf.wrapping_add(in_f.pos as usize),
            (in_f.len - in_f.pos) as usize,
        );
        let flags = c.get_u8();
        let entity_id = wire_unzig(c.get_var());
        let month_id = wire_unzig(c.get_var()) as i32;
        let valid = c.get_mm(u32::from(ar.shape.nmeas));
        let skip = if (flags & 8) != 0 {
            c.get_mm(u32::from(ar.shape.nmeas))
        } else {
            mm_zero()
        };
        let dims = if (flags & 16) != 0 { c.get_u8() } else { 0 };
        let mut ts = 0i64;
        if (flags & 2) != 0 {
            let mut tbuf = [0u8; 8];
            c.get_bytes(&mut tbuf);
            ts = i64::from_ne_bytes(tbuf);
        }
        if c.bad {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "entity_month: truncated partition header",
            ));
        }
        let nvals = (if (flags & 4) != 0 { 1usize } else { 0usize })
            + (mm_popcount(valid) as usize)
            + (dims.count_ones() as usize);
        let mut values = [0i64; (SIFT_SCOPE_MEAS_CAP as usize) + SIFT_SCOPE_DIMS_CAP + 1];
        if nvals > 0 {
            let dst =
                sift_pg_base::guard::opt_slice_mut(values.as_mut_ptr().cast::<u8>(), nvals * 8);
            c.get_bytes(dst);
        }
        if c.bad {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "entity_month: truncated partition row",
            ));
        }
        in_f.pos = ((c.p as usize) - (in_f.buf as usize)) as u32;
        let mut n = 0usize;
        let part_id = if (flags & 4) != 0 {
            let v = values[n] as u64;
            n += 1;
            v
        } else {
            0
        };
        let k = EmKeyC {
            entity_id,
            part_id,
            month_id,
            is_excl: flags & 1,
            pad: [0; 3],
        };
        let zero = 0i64;
        let is_null = 1u8;
        let mut rows = SiftScopeRowsFullC::default();
        let rb = {
            let p = &mut rows;
            p.n = 1;
            p.time = if (flags & 2) != 0 { &ts } else { ptr::null() };
            for m in 0..u32::from(ar.shape.nmeas) {
                let mi = m as usize;
                if mm_test(valid, m) {
                    p.meas[mi] = &values[n];
                    n += 1;
                } else if !mm_test(skip, m) {
                    p.meas[mi] = &zero;
                    p.meas_null[mi] = &is_null;
                }
            }
            for d in 0..u32::from(ar.shape.ndims) {
                if ((dims >> d) & 1) != 0 {
                    p.dim[d as usize] = &values[n];
                    n += 1;
                }
            }
            p.as_rows()
        };
        sift_rs_f2a_em_add_row_key(a, &k, rb, 0, ptr::null())
    }
}
pub unsafe fn sift_rs_f2a_em_drain_parts(
    a: *mut SiftEntityMonthAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        let mut in_f = EmFrameInC {
            buf: ptr::null_mut(),
            pos: 0,
            len: 0,
            cap: 0,
        };
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        while !ar.sparse {
            if ar.parted {
                if ar.npend + ar.nparts > ar.pend_cap {
                    let cap = (ar.pend_cap * 2).max(ar.npend + ar.nparts);
                    ar.pend = regrow_in(
                        ar.mcxt,
                        ar.pend.cast(),
                        (cap as usize) * size_of::<EmPartFileC>(),
                    )
                    .cast::<EmPartFileC>();
                    ar.pend_cap = cap;
                }
                for p in 0..(ar.nparts as usize) {
                    status = sift_f2a_em_flush_frame(ar.parts[p].f, &mut ar.parts[p].frame);
                    if !status.is_ok() {
                        break;
                    }
                }
                if !status.is_ok() {
                    break;
                }
                for p in 0..(ar.nparts as usize) {
                    pfree(ar.parts[p].frame.data.cast::<u8>());
                    ar.parts[p].frame.data = ptr::null_mut();
                    ar.parts[p].frame.len = 0;
                    ar.parts[p].frame.maxlen = 0;
                    ar.pend.add(ar.npend as usize).write(ar.parts[p]);
                    ar.npend += 1;
                }
                ar.parted = false;
            }
            if ar.npend == 0 {
                break;
            }
            let (pf_f, pf_n, pf_used) = {
                let pf = &sift_pg_base::guard::opt_slice(ar.pend, (ar.npend) as usize)
                    [(ar.npend - 1) as usize];
                (pf.f, pf.n, pf.used)
            };
            if pf_n > u64::from(ar.cap - ar.n) {
                status = sift_f2a_em_spill(a);
                if !status.is_ok() {
                    break;
                }
            }
            if ar.sparse {
                break;
            }
            ar.part_used = pf_used;
            status = crate::call_host_ptr(|err| sift_host_buffile_seek(pf_f, 0, 0, 0, err));
            if !status.is_ok() {
                status = Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "entity_month: rewind failed",
                ));
                break;
            }
            for i in 0..pf_n {
                if ar.sparse {
                    break;
                }
                if (i & (EM_CHECK_STRIDE - 1)) == 0 {
                    let mut ab = false;
                    status = sift_rs_f2a_em_aborted(a, &mut ab);
                    if !status.is_ok() || ab {
                        break;
                    }
                }
                if in_f.pos >= in_f.len {
                    status = crate::f2::cube::ent_month::run_writer::sift_rs_f2a_em_frame_next(
                        pf_f.cast(),
                        &mut in_f,
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                status = em_replay_row(a, &mut in_f);
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() || ar.sparse {
                break;
            }
            let pend = sift_pg_base::guard::opt_slice_mut(ar.pend, ar.npend as usize);
            ar.npend -= 1;
            sift_f2a_buffile_close_slot(&mut pend[ar.npend as usize].f);
            in_f.pos = 0;
            in_f.len = 0;
        }
        pfree(in_f.buf);
        status
    }
}
pub unsafe fn sift_em_part_local_sparse(ar: &SiftEntityMonthAccC) -> bool {
    if ar.max_entries == u32::MAX || ar.nparts_seen < 2 || ar.cur_part_id == 0 {
        return false;
    }
    let mut rows = 0u64;
    let mut ents = 0u64;
    for i in 0..(ar.n as usize) {
        let h = unsafe { &*em_slot_at(ar, i as u32).cast::<EmSlotHdrC>() };
        if h.k.part_id != ar.cur_part_id {
            rows += h.row_count;
            ents += 1;
        }
    }
    let min_rows = em_min_rows(ar.map_sparse, ar.shape.ndims);
    ents >= 16 && rows < ents * (min_rows / 2)
}
pub unsafe fn sift_rs_f2a_em_fold_rows(
    a: *mut SiftEntityMonthAccC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    want_filter: bool,
    dual: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *ok_out = false;
        if !sift_em_live(a) {
            return Ok(());
        }
        let mut has_rows = false;
        let mut has_cube = false;
        sift_f2a_gran_source_caps(src, &mut has_rows, &mut has_cube);
        if !has_rows {
            return sift_f2a_em_drop(a);
        }
        let mut rows: SiftScopeRowsFullC = sift_pg_base::zero::FromZeros::new_zeroed();
        rows.want_filter = want_filter;
        let rows = &mut rows;
        let mut map = ptr::null();
        sift_f2a_gran_source_rows_direct(src, gidx, rows, &mut map)?;
        let rb = rows.as_rows();
        for r in 0..rb.n {
            if !sift_em_live(a) {
                break;
            }
            let ri = r as usize;
            let excl = !rb.excluded.is_null() && {
                sift_pg_base::guard::opt_slice(rb.excluded, rb.n as usize)[ri] != 0
            };
            if !rb.member_null.is_null() {
                if sift_pg_base::guard::opt_slice(rb.member_null, rb.n as usize)[ri] != 0 {
                    continue;
                }
            }
            if excl && !dual {
                continue;
            }
            let mem = sift_pg_base::guard::opt_slice(rb.member, rb.n as usize)[ri];
            sift_f2a_em_add_row_map(a, mem, rb, r, map, u8::from(excl))?;
        }
        *ok_out = true;
        Ok(())
    }
}
