use crate::c::sift_host_limit_get;
use crate::plan::abi::star::{
    CSiftStarRow, MAXIMUM_ALIGNOF, SIFT_STAR_MAX_PAY, SSC_STR, star_bitmap_bytes, star_dense_has, star_dense_row,
    star_period,
};
use crate::plan::common::c_slice;
use crate::plan::consts::SSC_INT;
use core::mem::MaybeUninit;
use core::ptr;
use sift_cost::star::dim_cost::{
    STAR_DENSE_KEY_MAX, StarDensePlanReserveArgs, star_arena_grown_calc, star_dense_bytes_calc, star_dense_cap_slots,
    star_dense_next_slot, star_dense_plan_reserve, star_payload_width,
};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_core::sys::root::host_alloc_in;
#[inline]
fn set_bit(bits: &mut [u64], s: u64, on: bool) {
    if on {
        bits[(s >> 6) as usize] |= 1u64 << (s & 63);
    }
}
#[inline]
fn put_value(pay: &mut [MaybeUninit<u8>], width: usize, slot: usize, value: u64) {
    let bytes = value.to_ne_bytes();
    let start = if cfg!(target_endian = "little") { 0 } else { bytes.len() - width };
    let dst = &mut pay[slot * width..][..width];
    for (out, &byte) in dst.iter_mut().zip(&bytes[start..]) {
        out.write(byte);
    }
}
#[inline]
fn extend_grid(d: &mut CSiftStarDim, cap: u64) {
    let old_cap = u64::from(d.dcap);
    unsafe {
        let old = star_bitmap_bytes(old_cap) as usize;
        let new = star_bitmap_bytes(cap) as usize;
        for bits in core::iter::once(&mut d.dhas).chain(&mut d.dnull[..d.shape.npay as usize]) {
            *bits = crate::c::sift_host_realloc((*bits).cast(), ptr::null_mut(), (new).max(1), ptr::null_mut()).cast();
            (*bits).cast::<u8>().add(old).write_bytes(0, new - old);
        }
        for c in 0..(d.shape.npay as usize) {
            let w = d.shape.pay_width(c) as usize;
            d.dpay[c] = (crate::c::sift_host_realloc(
                d.dpay[c].cast(),
                ptr::null_mut(),
                ((cap as usize) * w).max(1),
                ptr::null_mut(),
            ))
            .cast();
            if !d.dlen[c].is_null() {
                d.dlen[c] = crate::c::sift_host_realloc(
                    d.dlen[c].cast(),
                    core::ptr::null_mut(),
                    ((cap as usize) * 4).max(1),
                    core::ptr::null_mut(),
                )
                .cast();
            }
        }
    }
    d.dcap = cap as u32;
}
fn regrid(d: &mut CSiftStarDim, base: i64, cap: u64) {
    unsafe {
        let sh = d.shape;
        let bbytes = star_bitmap_bytes(cap) as usize;
        let mut pay: [*mut u8; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];
        let mut nul: [*mut u64; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];
        let mut len: [*mut u32; SIFT_STAR_MAX_PAY] = [ptr::null_mut(); SIFT_STAR_MAX_PAY];
        let has = {
            let h = host_alloc_in(ptr::null_mut(), bbytes, 8, true).cast::<u64>();
            for c in 0..(sh.npay as usize) {
                let w = sh.pay_width(c) as usize;
                pay[c] = host_alloc_in(ptr::null_mut(), (cap as usize) * w, 8, false).cast();
                nul[c] = host_alloc_in(ptr::null_mut(), bbytes, 8, true).cast::<u64>();
                if sh.pcls[c] == SSC_STR {
                    len[c] = host_alloc_in(ptr::null_mut(), (cap as usize) * 4, 8, false).cast();
                }
            }
            h
        };
        let old_dcap = u64::from(d.dcap);
        let words = cap.div_ceil(64) as usize;
        let occupied = opt_slice_mut(has, words);
        for s in star_dense_slots(d) {
            let t = (d.dbase.wrapping_add(s as i64).wrapping_sub(base)) as u64;
            set_bit(occupied, t, true);
            for c in 0..(sh.npay as usize) {
                let w = sh.pay_width(c) as usize;
                sift_pg_base::guard::copy_opt(d.dpay[c].add((s as usize) * w), pay[c].add((t as usize) * w), w);
                let is_null = ((*d.dnull[c].add((s >> 6) as usize) >> (s & 63)) & 1) != 0;
                set_bit(opt_slice_mut(nul[c], words), t, is_null);
                if !len[c].is_null() {
                    *len[c].add(t as usize) = *d.dlen[c].add(s as usize);
                }
            }
        }
        let cur_b = dense_bytes_of(&sh, old_dcap, d.arena_cap);
        let new_b = dense_bytes_of(&sh, cap, 0);
        d.peak_bytes = d.peak_bytes.max(cur_b + new_b);
        sift_star_dense_free(d);
        d.dhas = has;
        let npay = sh.npay as usize;
        d.dpay[..npay].copy_from_slice(&pay[..npay]);
        d.dnull[..npay].copy_from_slice(&nul[..npay]);
        d.dlen[..npay].copy_from_slice(&len[..npay]);
        d.dbase = base;
        d.dcap = cap as u32;
    }
}
pub unsafe fn sift_star_dense_next(d_ptr: &CSiftStarDim, s: u64) -> u64 {
    let (d, dhas_s) = unsafe {
        let d = d_ptr;
        (d, c_slice(d.dhas, u64::from(d.dcap).div_ceil(64) as usize))
    };
    star_dense_next_slot(dhas_s, u64::from(d.dcap), s)
}
pub(crate) unsafe fn star_dense_slots(d: &CSiftStarDim) -> impl Iterator<Item = u64> + '_ {
    let dcap = u64::from(d.dcap);
    let dhas = unsafe { c_slice(d.dhas, dcap.div_ceil(64) as usize) };
    core::iter::successors(Some(star_dense_next_slot(dhas, dcap, 0)), move |&s| {
        Some(star_dense_next_slot(dhas, dcap, s + 1))
    })
    .take_while(move |&s| s < dcap)
}
fn widen_payload(d: &mut CSiftStarDim, shape: &CSiftStarShape) {
    for c in 0..(shape.npay as usize) {
        if shape.pwidth[c] != d.shape.pwidth[c] && d.dcap > 0 {
            let new_w = usize::from(shape.pwidth[c]);
            let len = d.dcap as usize * new_w;
            unsafe {
                d.dpay[c] = crate::c::sift_host_realloc(
                    d.dpay[c].cast(),
                    core::ptr::null_mut(),
                    len.max(1),
                    core::ptr::null_mut(),
                )
                .cast();
                for s in (0..d.dcap).rev() {
                    if star_dense_has(d, u64::from(s)) {
                        let v = d.rows().dense_bits(c, s as usize);
                        put_value(crate::guard::opt_slice_mut(d.dpay[c].cast(), len), new_w, s as usize, v);
                    }
                }
            }
        }
    }
    d.shape = *shape;
    if d.dcap > 0 {
        d.bytes = dense_bytes_of(&d.shape, u64::from(d.dcap), d.arena_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
    }
}
pub unsafe fn sift_star_dense_reserve(d: &mut CSiftStarDim, row: &CSiftStarRow) -> bool {
    unsafe {
        let k = row.key_i[0];
        if row.key_null[0] || !(-STAR_DENSE_KEY_MAX..=STAR_DENSE_KEY_MAX).contains(&k) {
            return false;
        }
        if star_dense_row(d, k) != 0 {
            return false;
        }
        let mut shape = d.shape;
        let (npay, mut strs) = (shape.npay as usize, 0u64);
        for c in 0..npay {
            if shape.pcls[c] == SSC_INT && !row.pay_null[c] {
                shape.pwidth[c] = shape.pwidth[c].max(star_payload_width(row.pay_i[c]));
            } else if shape.pcls[c] == SSC_STR && !row.pay_null[c] {
                strs += u64::from(row.pay_len[c]) + MAXIMUM_ALIGNOF;
            }
        }
        let grown_arena = if strs == 0 { d.arena_cap } else { arena_grown_of(d, strs) };
        let slots = star_dense_cap_slots(npay, &shape.pcls, &shape.pwidth, shape.budget, grown_arena);
        let cap_lim = slots.min(sift_host_limit_get(c"lookup_dense_max".as_ptr(), slots as i64) as u64);
        let Some(plan) = star_dense_plan_reserve(StarDensePlanReserveArgs {
            nkeys: shape.nkeys as usize,
            npay,
            kcls: &shape.kcls,
            pcls: &shape.pcls,
            old_pwidth: &d.shape.pwidth,
            new_pwidth: &shape.pwidth,
            is_period: star_period(shape.mode),
            dense_span: shape.dense_span,
            est_rows: shape.est_rows,
            budget: shape.budget,
            dcap: d.dcap,
            dbase: d.dbase,
            nrows: d.nrows,
            hull_min: d.hull_min,
            hull_max: d.hull_max,
            arena_cap: d.arena_cap,
            grown_arena_cap: grown_arena,
            strs,
            k,
            cap_lim,
        }) else {
            return false;
        };
        if plan.pay_grows {
            widen_payload(d, &shape);
        }
        if plan.need_widen {
            if d.dcap > 0 && plan.new_base == d.dbase {
                extend_grid(d, plan.new_cap);
            } else {
                regrid(d, plan.new_base, plan.new_cap);
            }
        }
        true
    }
}
pub unsafe fn sift_star_dense_put(d: &mut CSiftStarDim, row: &CSiftStarRow) {
    unsafe {
        let sh = d.shape;
        let k = row.key_i[0];
        let s = (k - d.dbase) as u64;
        let words = d.dcap.div_ceil(64) as usize;
        set_bit(opt_slice_mut(d.dhas, words), s, true);
        for c in 0..(sh.npay as usize) {
            let isnull = row.pay_null[c];
            set_bit(opt_slice_mut(d.dnull[c], words), s, isnull);
            let width = sh.pay_width(c) as usize;
            put_value(
                crate::guard::opt_slice_mut(d.dpay[c].cast(), d.dcap as usize * width),
                width,
                s as usize,
                if isnull { 0 } else { row.pay_i[c] as u64 },
            );
            if sh.pcls[c] == SSC_STR {
                *d.dlen[c].add(s as usize) = if isnull { 0 } else { row.pay_len[c] };
            }
        }
        d.hull_min = d.hull_min.min(k);
        d.hull_max = d.hull_max.max(k);
        d.nrows += 1;
        d.bytes = dense_bytes_of(&sh, u64::from(d.dcap), d.arena_cap);
        d.peak_bytes = d.peak_bytes.max(d.bytes);
    }
}
pub unsafe fn sift_star_dense_free(d: &mut CSiftStarDim) {
    unsafe {
        crate::c::sift_host_free(d.dhas);
        d.dhas = ptr::null_mut();
        for c in 0..(d.shape.npay as usize) {
            crate::c::sift_host_free(d.dpay[c]);
            crate::c::sift_host_free(d.dnull[c]);
            crate::c::sift_host_free(d.dlen[c]);
            d.dpay[c] = ptr::null_mut();
            d.dnull[c] = ptr::null_mut();
            d.dlen[c] = ptr::null_mut();
        }
    }
}
pub fn dense_bytes_of(sh: &CSiftStarShape, cap: u64, arena_cap: u64) -> u64 {
    star_dense_bytes_calc(sh.npay as usize, &sh.pcls, &sh.pwidth, cap, arena_cap)
}
pub fn arena_grown_of(d: &CSiftStarDim, len: u64) -> u64 {
    star_arena_grown_calc(d.arena_used, d.arena_cap, len)
}
