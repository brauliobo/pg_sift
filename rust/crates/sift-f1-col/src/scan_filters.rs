#![forbid(unsafe_code)]

//! Safe bitmap/selection/run-window filtering and rollup/caps aggregation helpers
//! drained from `src/col/f1/scan/pg2.c` and `src/col/f1/rollup.c`.

/// Combines match/nulls/ovf bitmaps into `bits` in place (`scan/pg2.c:r3_c_filter_inline_text_pg_try`).
pub fn combine_contains_mask(
    bits: &mut [u64],
    matched: &[u64],
    nulls: Option<&[u64]>,
    ovf: Option<&[u64]>,
    negate: bool,
) {
    for (w, b) in bits.iter_mut().enumerate() {
        let mut keep = if negate { !matched[w] } else { matched[w] };
        if let Some(ns) = nulls {
            keep &= !ns[w];
        }
        if let Some(os) = ovf {
            keep |= os[w];
        }
        *b &= keep;
    }
}

/// Initializes a live-row bitmap for an in-memory unit, clearing dead rows (`scan/pg2.c:r3_c_load_memory_pg_try`).
pub fn init_memory_live_bits(live: &mut [u64], nrows: u32, dead: &[u64]) {
    let full = (nrows / 64) as usize;
    let rem = nrows % 64;
    for w in live.iter_mut().take(full) {
        *w = u64::MAX;
    }
    if rem > 0 && full < live.len() {
        live[full] = (1u64 << rem) - 1;
    }
    for (l, &d) in live.iter_mut().zip(dead) {
        *l &= !d;
    }
}

/// Intersects `sel_bits` with row ordinals `ords`, writing the kept bits back into `sel_bits`
/// (`scan/pg2.c:r3_c_filter_run_window_try`).
pub fn intersect_sel_with_ords(sel_bits: &mut [u64], ords: &[u32]) {
    let mut keep = vec![0u64; sel_bits.len()];
    for &r in ords {
        let w = (r >> 6) as usize;
        let bit = 1u64 << (r & 63);
        if w < sel_bits.len() && (sel_bits[w] & bit) != 0 {
            keep[w] |= bit;
        }
    }
    sel_bits.copy_from_slice(&keep);
}

/// Finds the next set bit `>= from` in `bits`, or `bits.len() * 64` if none (`scan/pg2.c:sel_next`).
#[inline]
#[must_use]
pub fn sel_next_bit(bits: &[u64], from: u32) -> u32 {
    let mut w = (from / 64) as usize;
    let limit = (bits.len() as u32) * 64;
    if w >= bits.len() {
        return limit;
    }
    let mut m = bits[w] & (!0u64 << (from % 64));
    while m == 0 {
        w += 1;
        if w >= bits.len() {
            return limit;
        }
        m = bits[w];
    }
    (w as u32) * 64 + m.trailing_zeros()
}

/// Maps page-level offset mask `page_offs[..8]` intersected with unit offset mask `um[..8]`
/// into output row selection bits `out`, respecting `sel_bits` (`scan/pg2.c:select_page`).
pub fn select_page_offmask(
    lo: u32,
    hi: u32,
    lossy: bool,
    page_offs: &[u64; 8],
    um: &[u64; 8],
    sel_bits: &[u64],
    out: &mut [u64],
) {
    if lossy {
        for r in lo..hi {
            let w = (r >> 6) as usize;
            let bit = 1u64 << (r & 63);
            if (sel_bits[w] & bit) != 0 {
                out[w] |= bit;
            }
        }
        return;
    }
    let mut rank = 0u32;
    for k in 0..8 {
        let mut b = page_offs[k] & um[k];
        while b != 0 {
            let bit = b.trailing_zeros();
            let low_mask = (1u64 << bit) - 1;
            let r = lo + rank + (um[k] & low_mask).count_ones();
            let w = (r >> 6) as usize;
            let rbit = 1u64 << (r & 63);
            if (sel_bits[w] & rbit) != 0 {
                out[w] |= rbit;
            }
            b &= b - 1;
        }
        rank += um[k].count_ones();
    }
}

/// Finds the generation of the immutable segment present in `after` but absent from `before`
/// (`src/col/f1/rollup.c:new_gen`).
#[must_use]
pub fn rollup_new_gen(before_gens: &[u64], after: &[(u64, bool)]) -> u64 {
    let mut gen_out = 0u64;
    for &(g, is_imm) in after {
        if is_imm && !before_gens.contains(&g) {
            gen_out = g;
        }
    }
    gen_out
}

/// Computes `(queued_waiting, busy)` counts for `db` from `(req_db, busy)` pairs
/// (`src/col/f1/rollup.c:sift_col_rollup_counters`).
#[must_use]
pub fn rollup_count_db_reqs(reqs: &[(u32, bool)], db: u32) -> (i32, i32) {
    let mut queued = 0i32;
    let mut busy = 0i32;
    for &(rdb, is_busy) in reqs {
        if rdb == db {
            queued += 1;
            if is_busy {
                busy += 1;
            }
        }
    }
    (queued - busy, busy)
}

/// Removes all busy requests belonging to `db` in place (swap-remove), returning total skipped units
/// (`src/col/f1/rollup.c:worker_exit`).
pub fn rollup_drop_busy_for_db<T>(
    reqs: &mut [T],
    nreq: &mut usize,
    db: u32,
    mut inspect: impl FnMut(&T) -> (u32, bool, u32),
) -> i64 {
    let mut skipped = 0i64;
    let mut i = 0usize;
    while i < *nreq {
        let (rdb, busy, units) = inspect(&reqs[i]);
        if rdb == db && busy {
            skipped += i64::from(units);
            *nreq -= 1;
            reqs.swap(i, *nreq);
        } else {
            i += 1;
        }
    }
    skipped
}

/// Removes `db` from the active worker slot table (`src/col/f1/rollup.c:release_worker`).
pub fn rollup_release_worker_slot(
    worker_db: &mut [u32],
    last_launch: &mut [i64],
    nworkers: &mut usize,
    max_w: usize,
    db: u32,
) {
    let lim = (*nworkers).min(max_w);
    for i in 0..lim {
        if worker_db[i] == db {
            *nworkers -= 1;
            worker_db[i] = worker_db[*nworkers];
            last_launch[i] = last_launch[*nworkers];
            break;
        }
    }
}
