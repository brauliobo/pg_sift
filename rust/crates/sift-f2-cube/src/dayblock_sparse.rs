//! Sparse DayBlock singleton analyzer and wire codec (`dayblock_sparse.c`).

use sift_f2_wire::meas_mask::{
    SIFT_SCOPE_MEAS_CAP, SiftMeasMask, put_varint_vec, unzigzag, zigzag,
};
use sift_host::{Host, SiftError};

use crate::dayblock::{
    SP_ALL_MIDNIGHT, SP_ALL_NORMAL, SP_ALL_SINGLETON, SP_HAS_BINS, SP_HAS_FLOATS, SP_KNOWN,
    SP_MINMAX, SiftScopeDayTable,
};
use crate::shape::{
    SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SKIP, SiftScopeCubeAcc, SiftScopeShape, USECS_PER_DAY,
    f8_add, scope_day_end, scope_day_start,
};
use crate::wire::{WireCur, decode_cube, encode_cube};

// ---------------------------------------------------------------------------
// Sparse DayBlock codec (`dayblock_sparse.c`)
// ---------------------------------------------------------------------------

fn bins_zero5(b: &[u64; 5]) -> bool {
    (b[0] | b[1] | b[2] | b[3] | b[4]) == 0
}

fn bins_at_most_one5(b: &[u64; 5]) -> bool {
    b.iter().all(|&x| x <= 1) && b.iter().sum::<u64>() <= 1
}

fn day_is_singleton(dt: &SiftScopeDayTable, idx: usize) -> Option<(u64, bool)> {
    let de = &dt.entries[idx];
    let sh = &dt.shape;
    if de.row_count != 1
        || !de.has_time
        || de.time_min != de.time_max
        || de.time_nn != 1
        || de.time_min_cnt != 1
        || de.time_max_cnt != 1
        || u32::from(sh.nmeas) > SIFT_SCOPE_MEAS_CAP
    {
        return None;
    }
    let dstart = scope_day_start(de.day_id);
    let dend = scope_day_end(de.day_id);
    if de.time_min < dstart || de.time_min >= dend {
        return None;
    }
    let mut all_norm = true;
    for m in 0..usize::from(sh.nmeas) {
        let l = &de.leaves[m];
        let is_flt = sh.float_meas.test(m as u32);
        let is_bin = sh.bin_meas.test(m as u32);
        let base_flags =
            (if is_flt { SIFT_SLA_FLOAT } else { 0 }) | (if is_bin { SIFT_SLA_BINS } else { 0 });
        let stats_zero = l.min == 0
            && l.max == 0
            && l.sum == 0
            && l.min_cnt == 0
            && l.max_cnt == 0
            && l.sum_f.to_bits() == 0
            && bins_zero5(&l.bin_n);
        if (l.zflags & SIFT_SLA_SKIP) != 0 {
            if l.zflags != (base_flags | SIFT_SLA_SKIP) || l.nnull != 0 || !stats_zero {
                return None;
            }
            all_norm = false;
            continue;
        }
        if l.zflags != base_flags {
            return None;
        }
        if l.nnull == 1 {
            if !stats_zero {
                return None;
            }
            all_norm = false;
            continue;
        }
        if l.nnull != 0 || l.min != l.max || l.min_cnt != 1 || l.max_cnt != 1 {
            return None;
        }
        if is_flt {
            let x = f64::from_bits(l.min as u64);
            let s = 0.0f64 + x;
            if l.sum != 0 || l.sum_f.to_bits() != s.to_bits() {
                return None;
            }
        } else if l.sum != i128::from(l.min) || l.sum_f.to_bits() != 0 {
            return None;
        }
        if is_bin {
            if !bins_at_most_one5(&l.bin_n) {
                return None;
            }
        } else if !bins_zero5(&l.bin_n) {
            return None;
        }
    }
    Some(((de.time_min - dstart) as u64, all_norm))
}

pub fn analyze_sparse(dt: &SiftScopeDayTable, start: usize, nentries: usize) -> u8 {
    let mut vf = SP_ALL_SINGLETON | SP_ALL_MIDNIGHT | SP_ALL_NORMAL;
    if dt.shape.bin_meas.any() {
        vf |= SP_HAS_BINS;
    }
    if dt.shape.float_meas.any() {
        vf |= SP_HAS_FLOATS;
    }
    if dt.shape.minmax {
        vf |= SP_MINMAX;
    }
    for i in 0..nentries {
        match day_is_singleton(dt, start + i) {
            None => vf &= !SP_ALL_SINGLETON,
            Some((toff, all_norm)) => {
                if toff != 0 {
                    vf &= !SP_ALL_MIDNIGHT;
                }
                if !all_norm {
                    vf &= !SP_ALL_NORMAL;
                }
            }
        }
    }
    vf
}

pub(crate) fn write_sparse_header(out: &mut Vec<u8>, sh: &SiftScopeShape, vf: u8) {
    out.push(vf);
    put_varint_vec(out, u64::from(sh.nmeas));
    if (vf & SP_HAS_FLOATS) != 0 {
        sh.float_meas.encode_wire(u32::from(sh.nmeas), out);
    }
    if (vf & SP_HAS_BINS) != 0 {
        sh.bin_meas.encode_wire(u32::from(sh.nmeas), out);
    }
}

pub(crate) fn write_sparse_day(
    out: &mut Vec<u8>,
    dt: &SiftScopeDayTable,
    idx: usize,
    vf: u8,
    host: Option<&dyn Host>,
) -> Result<(), SiftError> {
    let Some((toff, _)) = day_is_singleton(dt, idx) else {
        out.push(1);
        let cube = dt.entry_to_cube(idx);
        let mut cb = Vec::new();
        encode_cube(&cube, host, &mut cb)?;
        put_varint_vec(out, cb.len() as u64);
        out.extend_from_slice(&cb);
        return Ok(());
    };
    if (vf & SP_ALL_SINGLETON) == 0 {
        out.push(0);
    }
    if (vf & SP_ALL_MIDNIGHT) == 0 {
        put_varint_vec(out, toff);
    }
    let de = &dt.entries[idx];
    let sh = &dt.shape;
    let nm = usize::from(sh.nmeas);
    if (vf & SP_ALL_NORMAL) == 0 && nm > 0 {
        let nstat = nm.div_ceil(4);
        let mut stat = vec![0u8; nstat];
        for m in 0..nm {
            let code = if (de.leaves[m].zflags & SIFT_SLA_SKIP) != 0 {
                2u8
            } else if de.leaves[m].nnull > 0 {
                1u8
            } else {
                0u8
            };
            stat[m >> 2] |= code << ((m & 3) * 2);
        }
        out.extend_from_slice(&stat);
    }
    for m in 0..nm {
        let l = &de.leaves[m];
        if (l.zflags & SIFT_SLA_SKIP) != 0 || l.nnull > 0 {
            continue;
        }
        if sh.float_meas.test(m as u32) {
            out.extend_from_slice(&l.min.to_le_bytes());
        } else {
            put_varint_vec(out, zigzag(l.min));
        }
        if sh.bin_meas.test(m as u32) {
            let bi = (0u8..5)
                .find(|&b| l.bin_n[usize::from(b)] == 1)
                .unwrap_or(5);
            out.push(bi);
        }
    }
    Ok(())
}

pub(crate) fn read_sparse_header(c: &mut WireCur<'_>) -> Result<(SiftScopeShape, u8), SiftError> {
    let vf = c.get_u8();
    if c.is_bad() || (vf & !SP_KNOWN) != 0 {
        return Err(SiftError::corrupt_data("invalid sparse dayblock flags"));
    }
    let nmeas = c.get_var();
    if c.is_bad() || nmeas > u64::from(SIFT_SCOPE_MEAS_CAP) {
        return Err(SiftError::corrupt_data("invalid sparse dayblock nmeas"));
    }
    let fmask = if (vf & SP_HAS_FLOATS) != 0 {
        c.get_mm(nmeas as u32)
    } else {
        SiftMeasMask::ZERO
    };
    let bmask = if (vf & SP_HAS_BINS) != 0 {
        c.get_mm(nmeas as u32)
    } else {
        SiftMeasMask::ZERO
    };
    if c.is_bad()
        || (fmask | bmask)
            .andnot(SiftMeasMask::low_bits(nmeas as u32))
            .any()
    {
        return Err(SiftError::corrupt_data(
            "invalid sparse dayblock float/bin masks",
        ));
    }
    Ok((
        SiftScopeShape {
            nmeas: nmeas as u16,
            float_meas: fmask,
            bin_meas: bmask,
            minmax: (vf & SP_MINMAX) != 0,
            ..SiftScopeShape::default()
        },
        vf,
    ))
}

pub(crate) fn read_sparse_day(
    c: &mut WireCur<'_>,
    sh: &SiftScopeShape,
    vf: u8,
    day_id: i32,
    want: bool,
    host: Option<&dyn Host>,
) -> Result<Option<SiftScopeCubeAcc>, SiftError> {
    if (vf & SP_ALL_SINGLETON) == 0 {
        let kind = c.get_u8();
        if c.is_bad() || kind > 1 {
            return Err(SiftError::corrupt_data("invalid sparse dayblock kind byte"));
        }
        if kind == 1 {
            let clen = c.get_var() as usize;
            let cbytes = c.get_bytes(clen);
            if c.is_bad() {
                return Err(SiftError::corrupt_data(
                    "truncated sparse dayblock fallback cube",
                ));
            }
            return if want {
                Ok(Some(decode_cube(cbytes, host)?))
            } else {
                Ok(None)
            };
        }
    }
    let toff = if (vf & SP_ALL_MIDNIGHT) == 0 {
        let t = c.get_var();
        if c.is_bad() || t >= USECS_PER_DAY as u64 {
            return Err(SiftError::corrupt_data(
                "invalid sparse dayblock time offset",
            ));
        }
        t
    } else {
        0
    };
    let nm = usize::from(sh.nmeas);
    let stat = if (vf & SP_ALL_NORMAL) == 0 && nm > 0 {
        let nstat = nm.div_ceil(4);
        let b = c.get_bytes(nstat);
        if c.is_bad() {
            return Err(SiftError::corrupt_data(
                "truncated sparse dayblock status bytes",
            ));
        }
        for m in nm..(nstat * 4) {
            if ((b[m >> 2] >> ((m & 3) * 2)) & 3) != 0 {
                return Err(SiftError::corrupt_data(
                    "non-zero padding bits in sparse dayblock status",
                ));
            }
        }
        b
    } else {
        &[]
    };
    let dstart = scope_day_start(day_id);
    let dend = scope_day_end(day_id);
    if dstart >= dend || toff >= (dend - dstart) as u64 {
        return Err(SiftError::corrupt_data(
            "sparse dayblock time out of day bounds",
        ));
    }
    let mut cube = if want {
        let ts = dstart + toff as i64;
        let mut a = SiftScopeCubeAcc::new(*sh)?;
        a.row_count = 1;
        a.has_time = true;
        a.time_min = ts;
        a.time_max = ts;
        a.time_nn = 1;
        a.time_min_cnt = 1;
        a.time_max_cnt = 1;
        Some(a)
    } else {
        None
    };

    for m in 0..nm {
        let code = if (vf & SP_ALL_NORMAL) != 0 {
            0u8
        } else {
            (stat[m >> 2] >> ((m & 3) * 2)) & 3
        };
        if code == 3 {
            return Err(SiftError::corrupt_data(
                "invalid sparse dayblock leaf status code 3",
            ));
        }
        if code == 1 {
            if let Some(ref mut a) = cube {
                a.leaf[m].nnull = 1;
            }
            continue;
        }
        if code == 2 {
            if let Some(ref mut a) = cube {
                a.leaf[m].zflags |= SIFT_SLA_SKIP;
            }
            continue;
        }
        if sh.float_meas.test(m as u32) {
            let bits = c.get_i64_le();
            if c.is_bad() {
                return Err(SiftError::corrupt_data(
                    "truncated sparse dayblock float value",
                ));
            }
            if let Some(ref mut a) = cube {
                a.leaf[m].min = bits;
                a.leaf[m].max = bits;
                a.leaf[m].min_cnt = 1;
                a.leaf[m].max_cnt = 1;
                a.leaf[m].sum_f = 0.0;
                if !f8_add(&mut a.leaf[m].sum_f, f64::from_bits(bits as u64)) {
                    a.leaf[m].zflags |= SIFT_SLA_SKIP;
                }
            }
        } else {
            let v = unzigzag(c.get_var());
            if c.is_bad() {
                return Err(SiftError::corrupt_data(
                    "truncated sparse dayblock int value",
                ));
            }
            if let Some(ref mut a) = cube {
                a.leaf[m].min = v;
                a.leaf[m].max = v;
                a.leaf[m].sum = i128::from(v);
                a.leaf[m].min_cnt = 1;
                a.leaf[m].max_cnt = 1;
            }
        }
        if sh.bin_meas.test(m as u32) {
            let bi = c.get_u8();
            if c.is_bad() || bi > 5 {
                return Err(SiftError::corrupt_data("invalid sparse dayblock bin index"));
            }
            if let Some(ref mut a) = cube
                && bi < 5
            {
                a.leaf[m].bin_n[usize::from(bi)] = 1;
            }
        }
    }
    Ok(cube)
}
