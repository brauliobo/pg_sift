use crate::f2::cube::abi::{
    PG_MAX_ALLOC_SIZE, SIFT_SCOPE_MEAS_CAP, SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP,
    SiftMeasMaskC, SiftScopeCubeAccC, SiftScopeDayBlockEntryC, SiftScopeDayTableC, SiftScopeShapeC,
};
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, sift_scope_shape_compatible, sift_scube_free,
};
use crate::f2::cube::cubewire::scube_read_slice;
use crate::f2::cube::dayblock::{
    SIFT_AGG_USECS_PER_DAY, SIFT_DAYBLOCK_KEY_PACK, SIFT_DAYBLOCK_KEY_PACK_MAX_RAW,
    SIFT_DAYBLOCK_KNOWN, SIFT_DAYBLOCK_LZ4, dayblock_raw_inner, sday_merge_cube_mask_inner,
    sday_write_cube_vec, sift_scope_day_end, sift_scope_day_of, sift_scope_day_start,
    sift_scope_month_start, sift_test_scope_force_dense,
};
use crate::f2::cube::extrema::{
    i128_from_a8, i128_to_a8, leaf_add_f, mm_andnot, mm_any, mm_low_bits, mm_or, mm_test,
};
use crate::f2::cube::palloc;
use crate::f2::cube::wire::{
    WireCurC, lz4_decompress_exact, lz4_try_compress, put_mm, put_u8, put_var, require_lz4,
    scope_inner_lz4, si_append, wire_unzig, wire_zig,
};
use core::ffi::c_char;
use sift_abi::SiftStatus;
pub const SP_ALL_SINGLETON: u8 = 1 << 0;
pub const SP_ALL_MIDNIGHT: u8 = 1 << 1;
pub const SP_HAS_BINS: u8 = 1 << 2;
pub const SP_HAS_FLOATS: u8 = 1 << 3;
pub const SP_MINMAX: u8 = 1 << 4;
pub const SP_ALL_NORMAL: u8 = 1 << 5;
pub const SP_KNOWN: u8 =
    SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_HAS_BINS | SP_HAS_FLOATS | SP_MINMAX | SP_ALL_NORMAL;
#[inline]
fn bins_zero5(b: &[u64; 5]) -> bool {
    (b[0] | b[1] | b[2] | b[3] | b[4]) == 0
}
#[inline]
fn bins_at_most_one5(b: &[u64; 5]) -> bool {
    b[0] <= 1
        && b[1] <= 1
        && b[2] <= 1
        && b[3] <= 1
        && b[4] <= 1
        && (b[0] + b[1] + b[2] + b[3] + b[4]) <= 1
}
fn day_is_singleton(
    dt: &SiftScopeDayTableC,
    idx: u32,
    time_off_out: Option<&mut u64>,
    all_normal_out: Option<&mut bool>,
) -> bool {
    unsafe {
        let de = &sift_pg_base::guard::opt_slice(dt.e, dt.n as usize)[idx as usize];
        let sh = &dt.shape;
        let (nmeas, mut all_norm) = (usize::from(sh.nmeas), true);
        if de.row_count != 1
            || !de.has_time
            || de.time_min != de.time_max
            || de.time_nn != 1
            || de.time_min_cnt != 1
            || de.time_max_cnt != 1
            || u32::from(sh.nmeas) > SIFT_SCOPE_MEAS_CAP
        {
            return false;
        }
        let dstart = sift_scope_day_start(de.day_id);
        let dend = sift_scope_day_end(de.day_id);
        if de.time_min < dstart || de.time_min >= dend {
            return false;
        }
        for m in 0..nmeas {
            let l =
                &sift_pg_base::guard::opt_slice(dt.meas.add(de.slot as usize * nmeas), nmeas)[m];
            let is_flt = mm_test(sh.float_meas, m as u32);
            let is_bin = mm_test(sh.bin_meas, m as u32);
            let base_flags = (if is_flt { SIFT_SLA_FLOAT } else { 0 })
                | (if is_bin { SIFT_SLA_BINS } else { 0 });
            let leaf_stats_zero = |l: &crate::f2::cube::abi::SiftScopeLeafAggC| {
                l.min == 0
                    && l.max == 0
                    && i128_from_a8(l.sum) == 0
                    && l.min_cnt == 0
                    && l.max_cnt == 0
                    && l.sum_f.to_bits() == 0
                    && bins_zero5(&l.bin_n)
            };
            if (l.zflags & SIFT_SLA_SKIP) != 0 {
                if l.zflags != (base_flags | SIFT_SLA_SKIP) || l.nnull != 0 || !leaf_stats_zero(l) {
                    return false;
                }
                all_norm = false;
                continue;
            }
            if l.zflags != base_flags {
                return false;
            }
            if l.nnull == 1 {
                if !leaf_stats_zero(l) {
                    return false;
                }
                all_norm = false;
                continue;
            }
            if l.nnull != 0 || l.min != l.max || l.min_cnt != 1 || l.max_cnt != 1 {
                return false;
            }
            if is_flt {
                let s = 0.0f64 + f64::from_bits(l.min as u64);
                if i128_from_a8(l.sum) != 0 || l.sum_f.to_bits() != s.to_bits() {
                    return false;
                }
            } else if i128_from_a8(l.sum) != i128::from(l.min) || l.sum_f.to_bits() != 0 {
                return false;
            }
            let bins_ok = if is_bin {
                bins_at_most_one5(&l.bin_n)
            } else {
                bins_zero5(&l.bin_n)
            };
            if !bins_ok {
                return false;
            }
        }
        if let Some(t) = time_off_out {
            *t = (de.time_min - dstart) as u64;
        }
        if let Some(a) = all_normal_out {
            *a = all_norm;
        }
        true
    }
}
pub(crate) fn sparse_analyze_inner(dt: &SiftScopeDayTableC, start: u32, nentries: u32) -> u8 {
    let mut vf = SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_ALL_NORMAL;
    if mm_any(dt.shape.bin_meas) {
        vf |= SP_HAS_BINS;
    }
    if mm_any(dt.shape.float_meas) {
        vf |= SP_HAS_FLOATS;
    }
    if dt.shape.minmax {
        vf |= SP_MINMAX;
    }
    for i in 0..nentries {
        let (mut toff, mut an) = (0u64, true);
        if !day_is_singleton(dt, start + i, Some(&mut toff), Some(&mut an)) {
            vf &= !SP_ALL_SINGLETON;
            continue;
        }
        if toff != 0 {
            vf &= !SP_ALL_MIDNIGHT;
        }
        if !an {
            vf &= !SP_ALL_NORMAL;
        }
    }
    vf
}
pub(crate) fn sparse_write_header_vec(out: &mut Vec<u8>, sh: &SiftScopeShapeC, vf: u8) {
    put_u8(out, vf);
    put_var(out, u64::from(sh.nmeas));
    if (vf & SP_HAS_FLOATS) != 0 {
        put_mm(out, sh.float_meas, u32::from(sh.nmeas));
    }
    if (vf & SP_HAS_BINS) != 0 {
        put_mm(out, sh.bin_meas, u32::from(sh.nmeas));
    }
}
pub(crate) fn sparse_write_day_vec(
    out: &mut Vec<u8>,
    dt: &SiftScopeDayTableC,
    idx: u32,
    vf: u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut toff, mut an) = (0u64, true);
        if !day_is_singleton(dt, idx, Some(&mut toff), Some(&mut an)) {
            if (vf & SP_ALL_SINGLETON) != 0 {
                return Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "dayblock sparse: non-singleton in all-singleton block",
                ));
            }
            put_u8(out, 1);
            let mut cb = Vec::new();
            sday_write_cube_vec(dt, idx, &mut cb)?;
            put_var(out, cb.len() as u64);
            out.extend_from_slice(&cb);
            return Ok(());
        }
        if (vf & SP_ALL_SINGLETON) == 0 {
            put_u8(out, 0);
        }
        if (vf & SP_ALL_MIDNIGHT) == 0 {
            put_var(out, toff);
        }
        let de = &sift_pg_base::guard::opt_slice(dt.e, dt.n as usize)[idx as usize];
        let sh = &dt.shape;
        let nmeas = usize::from(sh.nmeas);
        if (vf & SP_ALL_NORMAL) == 0 && nmeas > 0 {
            let mut stat = [0u8; (SIFT_SCOPE_MEAS_CAP as usize).div_ceil(4)];
            let nstat = nmeas.div_ceil(4);
            for m in 0..nmeas {
                let l =
                    &sift_pg_base::guard::opt_slice(dt.meas.add(de.slot as usize * nmeas), nmeas)
                        [m];
                let code = if (l.zflags & SIFT_SLA_SKIP) != 0 {
                    2u8
                } else if l.nnull > 0 {
                    1u8
                } else {
                    0u8
                };
                stat[m >> 2] |= code << ((m & 3) * 2);
            }
            out.extend_from_slice(&stat[..nstat]);
        }
        for m in 0..nmeas {
            let l =
                &sift_pg_base::guard::opt_slice(dt.meas.add(de.slot as usize * nmeas), nmeas)[m];
            if (l.zflags & SIFT_SLA_SKIP) != 0 || l.nnull > 0 {
                continue;
            }
            if mm_test(sh.float_meas, m as u32) {
                out.extend_from_slice(&l.min.to_ne_bytes());
            } else {
                put_var(out, wire_zig(l.min));
            }
            if mm_test(sh.bin_meas, m as u32) {
                let mut bi = 5u8;
                for b in 0..5u8 {
                    if l.bin_n[b as usize] == 1 {
                        bi = b;
                        break;
                    }
                }
                put_u8(out, bi);
            }
        }
        Ok(())
    }
}
pub(crate) fn sparse_read_header_inner(
    c: &mut WireCurC,
    sh: &mut SiftScopeShapeC,
    vf_out: &mut u8,
) -> bool {
    let vf = c.get_u8();
    *sh = SiftScopeShapeC::default();
    if c.bad || (vf & !SP_KNOWN) != 0 {
        c.bad = true;
        return false;
    }
    let nmeas = c.get_var();
    if c.bad || nmeas > u64::from(SIFT_SCOPE_MEAS_CAP) {
        c.bad = true;
        return false;
    }
    let (mut fmask, mut bmask) = (SiftMeasMaskC::default(), SiftMeasMaskC::default());
    if (vf & SP_HAS_FLOATS) != 0 {
        fmask = c.get_mm(nmeas as u32);
    }
    if (vf & SP_HAS_BINS) != 0 {
        bmask = c.get_mm(nmeas as u32);
    }
    if c.bad || mm_any(mm_andnot(mm_or(fmask, bmask), mm_low_bits(nmeas as u32))) {
        c.bad = true;
        return false;
    }
    sh.nmeas = nmeas as u16;
    sh.float_meas = fmask;
    sh.bin_meas = bmask;
    sh.minmax = (vf & SP_MINMAX) != 0;
    *vf_out = vf;
    true
}
pub(crate) unsafe fn sparse_read_day_mask_inner(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    want: bool,
    meas_mask: SiftMeasMaskC,
    cube_out: *mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if (vf & SP_ALL_SINGLETON) == 0 {
            let kind = c.get_u8();
            if c.bad || kind > 1 {
                c.bad = true;
                return Ok(false);
            }
            if kind == 1 {
                let clen = c.get_var();
                if c.bad || clen > c.avail() as u64 {
                    c.bad = true;
                    return Ok(false);
                }
                if want {
                    let slice_bytes =
                        sift_pg_base::guard::opt_slice(c.p.cast::<u8>(), clen as usize);
                    let ok = scube_read_slice(slice_bytes, true, true, cube_out)?;
                    if !ok {
                        c.bad = true;
                        return Ok(false);
                    }
                }
                c.p = c.p.add(clen as usize);
                return Ok(true);
            }
        }
        let mut toff = 0u64;
        if (vf & SP_ALL_MIDNIGHT) == 0 {
            toff = c.get_var();
            if c.bad || toff >= SIFT_AGG_USECS_PER_DAY as u64 {
                c.bad = true;
                return Ok(false);
            }
        }
        let mut stat = [0u8; (SIFT_SCOPE_MEAS_CAP as usize).div_ceil(4)];
        let nmeas = usize::from(sh.nmeas);
        if (vf & SP_ALL_NORMAL) == 0 && nmeas > 0 {
            let nstat = nmeas.div_ceil(4);
            c.get_bytes(&mut stat[..nstat]);
            if c.bad {
                return Ok(false);
            }
            for m in nmeas..(nstat * 4) {
                if ((stat[m >> 2] >> ((m & 3) * 2)) & 3) != 0 {
                    c.bad = true;
                    return Ok(false);
                }
            }
        }
        let dstart = sift_scope_day_start(day_id);
        let dend = sift_scope_day_end(day_id);
        if dstart >= dend || toff >= (dend - dstart) as u64 {
            c.bad = true;
            return Ok(false);
        }
        if want {
            let ts = dstart + (toff as i64);
            scube_init_inner(cube_out, *sh)?;
            let cr = &mut *cube_out;
            cr.row_count = 1;
            cr.has_time = true;
            cr.time_min = ts;
            cr.time_max = ts;
            cr.time_nn = 1;
            cr.time_min_cnt = 1;
            cr.time_max_cnt = 1;
        }
        let leaves = if want {
            sift_pg_base::guard::opt_slice_mut((&*cube_out).leaf, nmeas)
        } else {
            &mut []
        };
        for m in 0..nmeas {
            let code = if (vf & SP_ALL_NORMAL) != 0 {
                0
            } else {
                (stat[m >> 2] >> ((m & 3) * 2)) & 3
            };
            if code == 3 {
                c.bad = true;
                break;
            }
            if code == 1 {
                if want && mm_test(meas_mask, m as u32) {
                    leaves[m].nnull = 1;
                }
                continue;
            }
            if code == 2 {
                if want && mm_test(meas_mask, m as u32) {
                    leaves[m].zflags |= SIFT_SLA_SKIP;
                }
                continue;
            }
            let want_m = want && mm_test(meas_mask, m as u32);
            if mm_test(sh.float_meas, m as u32) {
                let mut b = [0u8; 8];
                c.get_bytes(&mut b);
                if c.bad {
                    break;
                }
                if want_m {
                    let bits = i64::from_ne_bytes(b);
                    let l = &mut leaves[m];
                    l.min = bits;
                    l.max = bits;
                    l.min_cnt = 1;
                    l.max_cnt = 1;
                    l.sum_f = 0.0;
                    leaf_add_f(l, f64::from_bits(bits as u64));
                }
            } else {
                let v = wire_unzig(c.get_var());
                if c.bad {
                    break;
                }
                if want_m {
                    let l = &mut leaves[m];
                    l.min = v;
                    l.max = v;
                    l.sum = i128_to_a8(i128::from(v));
                    l.min_cnt = 1;
                    l.max_cnt = 1;
                }
            }
            if mm_test(sh.bin_meas, m as u32) {
                let bi = c.get_u8();
                if c.bad || bi > 5 {
                    c.bad = true;
                    break;
                }
                if want_m && bi < 5 {
                    leaves[m].bin_n[bi as usize] = 1;
                }
            }
        }
        if c.bad && want {
            sift_scube_free(cube_out);
        }
        Ok(!c.bad)
    }
}
pub(crate) unsafe fn sparse_read_day_inner(
    c: &mut WireCurC,
    sh: &SiftScopeShapeC,
    vf: u8,
    day_id: i32,
    want: bool,
    cube_out: *mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        sparse_read_day_mask_inner(
            c,
            sh,
            vf,
            day_id,
            want,
            crate::f2::cube::extrema::mm_all(),
            cube_out,
        )
    }
}
pub(crate) mod key_lz4;
pub use key_lz4::*;
pub(crate) use key_lz4::{
    lz4_wrap_read_ex_inner, lz4_wrap_write_alg_vec, sparse_key_walk_inner, sparse_merge_day_inner,
    sparse_merge_day_mask_inner,
};
