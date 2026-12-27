#![forbid(unsafe_code)]

//! Safe bitmap/selection/run-window filtering and rollup/caps aggregation helpers
//! drained from `src/col/f1/scan/pg2.c` and `src/col/f1/rollup.c`.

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
