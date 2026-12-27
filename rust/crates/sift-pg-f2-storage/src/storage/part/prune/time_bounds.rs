use super::*;

#[derive(Copy, Clone)]
enum ZoneProbe {
    HoldsNulls,
    HoldsNoNulls,
    ReachesRange,
    PassesRange,
}

fn eval_zone_probe(probe: ZoneProbe, z: &CZone, k: &CF2KeyRange, flags: u32) -> bool {
    match probe {
        ZoneProbe::HoldsNulls => z.nnull > 0,
        ZoneProbe::HoldsNoNulls => z.nnull == 0,
        ZoneProbe::ReachesRange => {
            if (z.flags & SIFT_ZONE_NONE) != 0 {
                (flags & SIFT_KEY_NULLS_FIRST) == 0
            } else if (flags & SIFT_KEY_DESC) != 0 {
                z.min <= k.ihi
            } else {
                z.max >= k.ilo
            }
        }
        ZoneProbe::PassesRange => {
            if (z.flags & SIFT_ZONE_NONE) != 0 {
                (flags & SIFT_KEY_NULLS_FIRST) == 0
            } else if (flags & SIFT_KEY_DESC) != 0 {
                z.max < k.ilo
            } else {
                z.min > k.ihi
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn first_true(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    zs: *const CSecDirEntry,
    ng: u32,
    col: c_int,
    k: &CF2KeyRange,
    flags: u32,
    probe: ZoneProbe,
) -> Result<u32, sift_host::SiftError> {
    let mut lo = 0u32;
    let mut hi = ng;
    let zsz = core::mem::size_of::<CZone>() as u64;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut z = CZone::default();
        let off = ((col as u64) * u64::from(ng) + u64::from(mid)) * zsz;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reads 24-byte `SiftZone` under SIFT_HOST_TRY.
        let st = unsafe {
            sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                zs,
                off,
                zsz,
                ptr::from_mut(&mut z).cast::<c_void>(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if eval_zone_probe(probe, &z, k, flags) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_f2_granule_spans`.
#[allow(clippy::too_many_arguments)]
/// # Safety
/// Caller upholds C-ABI invariants for `sift_f2_granule_spans`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_granule_spans(
    p_0: *mut sift_abi::HostRel,
    p_1: *const sift_pg_col::host::types::CSiftPart,
    p_2: *const c_void,
    p_3: *const CF2KeySet,
    p_4: *const c_void,
    p_5: *mut CF2Spans,
    p_6: *mut HostMemCtx,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_rs_f2_granule_spans(p_0, p_1, p_2, p_3, p_4, p_5, p_6, out, eb)
        })
    }
}

pub unsafe fn sift_rs_f2_granule_spans(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    f: *const c_void,
    ks: *const CF2KeySet,
    plan: *const c_void,
    out: *mut CF2Spans,
    cx: *mut HostMemCtx,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            let hdr = &*part.cast::<CPartHeaderData>();
            let ncols = u64::from(hdr.ncols);
            let ng = hdr.ngranules;
            let part_gen = hdr.part_gen;
            let (ksr, outr, planr) = (&*ks, &mut *out, &*plan.cast::<CSiftKeyPlan>());
            let plan_state = planr.state;
            let plan_lead = planr.lead;
            let zs = sift_f2d_part_section(part, SEC_ZONES);
            let in_key = part_gen >= ksr.trusted_gen;
            let km = if in_key && plan_state == SIFT_KEY_PLAN_RANGES {
                let mut kmp = ptr::null();
                sift_f2d_part_key_marks_try(rel, part, f, &mut kmp)?;
                kmp
            } else {
                ptr::null()
            };
            let max_spans = ng / 2 + ng % 2;
            let cap = if !km.is_null() {
                sift_f2d_key_span_capacity(plan, ng)
            } else if ksr.n_in_vals > 0 {
                max_spans
            } else {
                max_spans.min(ksr.n.max(0) as u32)
            };
            let spans: *mut [u32; 2] = if in_key && (cap as usize) > SIFT_F2_MAX_RANGES {
                let p = pg_alloc(cx, (cap as usize) * 8, false).cast::<[u32; 2]>();
                if p.is_null() {
                    return Err(oom_err());
                }
                p
            } else {
                outr.local.as_mut_ptr()
            };
            outr.items = spans;
            if plan_state == SIFT_KEY_PLAN_EMPTY || ng == 0 {
                *n_out = 0;
                return Ok(());
            }
            if !km.is_null() {
                let n = sift_f2d_key_marks_spans(km, plan, spans, !plan_lead.is_null());
                *n_out = n;
                return Ok(());
            }
            let fr = &*f.cast::<CSiftF2Rel>();
            let spec = ptr::from_ref(&fr.spec).cast::<c_void>();
            let int_keys = sift_f2d_spec_int_keys(spec);
            let zok = !zs.is_null()
                && (*zs).len == ncols * u64::from(ng) * (core::mem::size_of::<CZone>() as u64);
            if int_keys == 0 || !in_key || !zok {
                *spans = [0, ng];
                *n_out = 1;

                return Ok(());
            }
            let lead_col = c_int::from(*fr.spec.sort_cols);
            let lead_flags = u32::from(fr.spec.sort_flags[0]);
            if ksr.n_in_vals > 0 {
                let mut zones = vec![CZone::default(); ng as usize];
                let zbytes = (ng as u64) * (core::mem::size_of::<CZone>() as u64);
                let mut eb = SiftErrBuf::zeroed();
                let st = sift_f2d_part_read_sec_bytes_try(
                    rel,
                    part,
                    zs,
                    (lead_col as u64) * zbytes,
                    zbytes,
                    zones.as_mut_ptr().cast::<c_void>(),
                    &mut eb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &eb));
                }
                let vals = slice::from_raw_parts(ksr.extra.in_vals, ksr.n_in_vals as usize);
                let desc = (ksr.flags & SIFT_KEY_DESC) != 0;
                let mut n = 0usize;
                let mut at = 0usize;
                for (g_us, z) in zones.iter().enumerate() {
                    let g = g_us as u32;
                    if (z.flags & SIFT_ZONE_NONE) != 0 {
                        continue;
                    }
                    at += vals[at..].partition_point(|&v| if desc { v > z.max } else { v < z.min });
                    if at == vals.len() {
                        break;
                    }
                    if if desc {
                        vals[at] < z.min
                    } else {
                        vals[at] > z.max
                    } {
                        continue;
                    }
                    if n == 0 || (*spans.add(n - 1))[1] != g {
                        (*spans.add(n))[0] = g;
                        n += 1;
                    }
                    (*spans.add(n - 1))[1] = g + 1;
                }
                *n_out = n as c_int;
                return Ok(());
            }
            let mut n = 0usize;
            for i in 0..(ksr.n.max(0) as usize) {
                let kr = key_range_at(ksr, i);
                let mut g0 = 0u32;
                let mut g1 = ng;
                if kr.null_only && (lead_flags & SIFT_KEY_NULLS_FIRST) != 0 {
                    g1 = first_true(
                        rel,
                        part,
                        zs,
                        ng,
                        lead_col,
                        kr,
                        lead_flags,
                        ZoneProbe::HoldsNoNulls,
                    )?;
                } else if kr.null_only {
                    g0 = first_true(
                        rel,
                        part,
                        zs,
                        ng,
                        lead_col,
                        kr,
                        lead_flags,
                        ZoneProbe::HoldsNulls,
                    )?;
                } else if kr.has_lo || kr.has_hi {
                    if kr.has_lo {
                        g0 = first_true(
                            rel,
                            part,
                            zs,
                            ng,
                            lead_col,
                            kr,
                            lead_flags,
                            ZoneProbe::ReachesRange,
                        )?;
                    }
                    if kr.has_hi {
                        g1 = first_true(
                            rel,
                            part,
                            zs,
                            ng,
                            lead_col,
                            kr,
                            lead_flags,
                            ZoneProbe::PassesRange,
                        )?;
                    }
                }
                if g0 >= g1 {
                    continue;
                }
                if n > 0 && g0 <= (*spans.add(n - 1))[1] {
                    (*spans.add(n - 1))[1] = (*spans.add(n - 1))[1].max(g1);
                } else {
                    *spans.add(n) = [g0, g1];
                    n += 1;
                }
            }
            *n_out = n as c_int;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// # Safety
/// `preds` holds `npreds` entries; `ruse`, `lo`, `hi` are writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_time_window_leaf(
    col: c_int,
    preds: *const CColPred,
    npreds: c_int,
    ruse: *mut bool,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut r = LeadRange {
            lo: i64::MIN,
            hi: i64::MAX,
            ints_only: false,
            null_only: false,
            nan: false,
        };
        let pslice = if npreds <= 0 || preds.is_null() {
            &[]
        } else {
            slice::from_raw_parts(preds, npreds as usize)
        };
        for p in pslice {
            if p.col == col {
                lead_narrow(&mut r, p);
            }
        }

        *ruse = r.ints_only && !r.null_only;
        *lo = r.lo;
        *hi = r.hi;

        !(r.null_only && r.ints_only) && r.lo <= r.hi
    }
}

/// # Safety
/// `f`, `preds`, and `w` are valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_time_window(
    f: *const c_void,
    preds: *const CColPred,
    npreds: c_int,
    w: *mut CF2TimeWin,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let wr = &mut *w;
        *wr = CF2TimeWin::default();
        let tcols = (*f.cast::<CSiftF2Rel>()).spec.time_cols;
        for (s, &tc) in tcols.iter().enumerate().take(SIFT_MANIFEST_TIME_COLS) {
            if tc > 0
                && !sift_f2_time_window_leaf(
                    tc - 1,
                    preds,
                    npreds,
                    &mut wr.ruse[s],
                    &mut wr.lo[s],
                    &mut wr.hi[s],
                )
            {
                return false;
            }
        }
        true
    }
}

#[inline]
fn time_meets(tmin: i64, tmax: i64, lo: i64, hi: i64) -> bool {
    tmin <= tmax && tmax >= lo && tmin <= hi
}

#[inline]
fn bounds_meet_time(
    flags: u32,
    bits: [u32; 2],
    tmin: [i64; 2],
    tmax: [i64; 2],
    wr: &CF2TimeWin,
) -> bool {
    for (s, &bit) in bits.iter().enumerate() {
        if wr.ruse[s] && (flags & bit) != 0 && !time_meets(tmin[s], tmax[s], wr.lo[s], wr.hi[s]) {
            return false;
        }
    }
    true
}

/// # Safety
/// `e` points to `SiftPartitionEntry`; `w` points to `CF2TimeWin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_entry_meets_time(e: *const c_void, w: *const CF2TimeWin) -> bool {
    // SAFETY: `w` and `e` point to valid C structs.
    let (wr, er) = unsafe { (&*w, &*e.cast::<CSiftPartitionEntry>()) };
    bounds_meet_time(
        er.flags,
        [SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1],
        er.time_min,
        er.time_max,
        wr,
    )
}

/// # Safety
/// `d` points to `SiftPartDesc`; `w` points to `CF2TimeWin`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_part_meets_time(d: *const c_void, w: *const CF2TimeWin) -> bool {
    // SAFETY: `w` and `d` point to valid C structs.
    let (wr, dr) = unsafe { (&*w, &*d.cast::<CSiftPartDesc>()) };
    bounds_meet_time(
        u32::from(dr.flags),
        [SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1],
        dr.time_min,
        dr.time_max,
        wr,
    )
}

/// # Safety
/// `tv`, `keys`, and `win` are nullable pointers to their C structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_l0_bounds_wanted(
    tv: *const c_void,
    keys: *const CF2KeySet,
    win: *const CF2TimeWin,
    key_sig: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if tv.is_null() {
            return false;
        }
        let tvr = &*tv.cast::<CSiftPartTailView>();
        if tvr.l0_head == INVALID_BLOCK_NUMBER {
            return false;
        }
        let b = &tvr.l0_bounds;
        let flags = b.flags;
        if flags == 0 {
            return true;
        }
        if (flags & SIFT_L0B_NONEMPTY) == 0 {
            return false;
        }
        if !win.is_null() {
            let wr = &*win;
            let bits = [SIFT_L0B_HAS_TIME0, SIFT_L0B_HAS_TIME1];
            for (s, &bit) in bits.iter().enumerate() {
                if wr.ruse[s]
                    && (flags & bit) != 0
                    && !time_meets(b.time_min[s], b.time_max[s], wr.lo[s], wr.hi[s])
                {
                    return false;
                }
            }
        }
        if !keys.is_null() && (flags & SIFT_L0B_HAS_KEYS) != 0 {
            let ksr = &*keys;
            if b.key_sig == key_sig
                && (ksr.n_in_vals > 0 || ksr.n > 1 || ksr.hull.has_lo || ksr.hull.has_hi)
            {
                let mut bd: CSiftPartDesc = core::mem::zeroed();
                bd.part_gen = u64::MAX;
                bd.key_lo = b.key_lo;
                bd.key_hi = b.key_hi;
                if !sift_f2_part_overlaps(ptr::from_ref(&bd).cast::<c_void>(), keys) {
                    return false;
                }
            }
        }
        true
    }
}

fn time_hot_cut(time_unit: i64) -> i64 {
    // SAFETY: calls PG `GetCurrentTimestamp()`.
    let now = unsafe { sift_f2d_get_current_timestamp() };
    if time_unit == 0 {
        return i64::MIN;
    }
    (now / USECS_PER_DAY - SIFT_HOT_WINDOW_DAYS) * USECS_PER_DAY / time_unit
}

/// # Safety
/// `f` points to `SiftF2Rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_hot_cut(f: *const c_void) -> i64 {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    time_hot_cut(unsafe { (*f.cast::<CSiftF2Rel>()).time_unit[0] })
}

/// # Safety
/// `f` points to `SiftF2Rel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_rel_cut(f: *const c_void) -> CCompactCut {
    // SAFETY: `f` points to a valid `SiftF2Rel`.
    let fr = unsafe { &*f.cast::<CSiftF2Rel>() };
    let tu = fr.time_unit[0];
    CCompactCut {
        slot: 0,
        _pad0: 0,
        at: time_hot_cut(tu),
        tier: true,
        _pad1: [0; 3],
        epoch_kind: if tu != 0 {
            fr.epoch_kind
        } else {
            SIFT_EPOCH_NONE
        },
        epoch_mult: (fr.epoch_mult as i32).max(1),
        _pad2: 0,
        time_unit: tu,
    }
}

/// # Safety
/// `s` points to `SiftF2Store`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_store_cut(s: *const c_void) -> CCompactCut {
    // SAFETY: `s` points to a valid `SiftF2Store`.
    let sr = unsafe { &*s.cast::<CSiftF2Store>() };
    // SAFETY: `sr.host` points to a valid `SiftF2HostOps` when non-null.
    let hot = !sr.host.is_null() && unsafe { (*sr.host).hot_tier };
    let tu = sr.time_unit[0];
    CCompactCut {
        slot: 0,
        _pad0: 0,
        at: if hot { time_hot_cut(tu) } else { i64::MIN },
        tier: hot,
        _pad1: [0; 3],
        epoch_kind: if tu != 0 {
            sr.epoch_kind
        } else {
            SIFT_EPOCH_NONE
        },
        epoch_mult: (sr.epoch_mult as i32).max(1),
        _pad2: 0,
        time_unit: tu,
    }
}
