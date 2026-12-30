use crate::c::sift_host_alloc;
use crate::plan::common::{c_slice, c_slice_mut};
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::SiftErrBuf;
pub use sift_pg_base::abi::agg_types::{SiftAdaptiveFilter, SiftConjunctInit, SiftConjunctState};
use sift_vec::adapt::{
    AFILT_ALPHA, AFILT_EPOCH, AFILT_EXPLORE, AFILT_HYSTERESIS, AFILT_SAMPLE, AFILT_W_IO_COLD,
    AFILT_W_IO_WARM, AFILT_WARMUP, AFILT_WINDOW, CostClass, cost_class_ns,
};
#[inline]
fn slot_rank(st: &[SiftConjunctState], order: &[c_int], pos: usize, w_io: f64) -> f64 {
    let s = &st[order[pos] as usize];
    let shared_col = order[..pos]
        .iter()
        .any(|&prev| st[prev as usize].col == s.col);
    let io = if shared_col { 0.0 } else { s.io };
    (s.cpu + w_io * io) / (1.0 - s.pass).max(0.01)
}
fn reorder_and_cluster(
    st: &[SiftConjunctState],
    order: &mut [c_int],
    seg_end: &[c_int],
    io_cold: bool,
    hysteresis: f64,
    reorders: &mut u32,
) {
    let n = st.len();
    let w_io = if io_cold {
        AFILT_W_IO_COLD
    } else {
        AFILT_W_IO_WARM
    };
    let mut a = 0usize;
    while let Some(&end) = seg_end[..n].get(a) {
        let b = (end as usize).min(n);
        for j in (a + 1)..b {
            for k in (a + 1..=j).rev() {
                if slot_rank(st, order, k, w_io) < slot_rank(st, order, k - 1, w_io) * hysteresis {
                    order.swap(k, k - 1);
                    *reorders += 1;
                } else {
                    break;
                }
            }
        }
        for pos in a..b {
            let target_col = st[order[pos] as usize].col;
            if let Some(rel) = order[(pos + 2).min(b)..b]
                .iter()
                .position(|&s| st[s as usize].col == target_col)
            {
                let q = pos + 2 + rel;
                let moved = order[q];
                order.copy_within((pos + 1)..q, pos + 2);
                order[pos + 1] = moved;
                *reorders += 1;
            }
        }
        a = b.max(a + 1);
    }
}
pub fn sift_cost_class_ns(c: c_int) -> f64 {
    let cls = match c {
        0 => CostClass::Const,
        1 => CostClass::BoolBits,
        2 => CostClass::Rle,
        3 => CostClass::DictBitset,
        4 => CostClass::Delta,
        5 => CostClass::Num64,
        6 => CostClass::Fsst,
        7 => CostClass::DimSemi,
        _ => CostClass::StrBlock,
    };
    cost_class_ns(cls)
}
pub unsafe fn sift_afilt_init(
    af: *mut SiftAdaptiveFilter,
    init: *const SiftConjunctInit,
    n: c_int,
    io_cold: bool,
) {
    unsafe {
        let Some(af_ref) = af.as_mut() else {
            return;
        };
        let alloc_n = n.max(1) as usize;
        let mut eb = SiftErrBuf::default();
        let order = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            alloc_n * 4 * size_of::<c_int>(),
            align_of::<c_int>(),
            true,
            &mut eb,
        )
        .cast::<c_int>();
        let st = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            alloc_n * size_of::<SiftConjunctState>(),
            align_of::<SiftConjunctState>(),
            true,
            &mut eb,
        )
        .cast::<SiftConjunctState>();
        let n_u = n.max(0) as usize;
        let (cur, seg_start, seg_end) = if order.is_null() {
            (ptr::null_mut(), ptr::null_mut(), ptr::null_mut())
        } else {
            (order.add(n_u), order.add(2 * n_u), order.add(3 * n_u))
        };
        *af_ref = SiftAdaptiveFilter {
            n,
            io_cold,
            order,
            cur,
            seg_start,
            seg_end,
            explore_cursor: 0,
            explore_slot: -1,
            granules_seen: 0,
            n_reorders: 0,
            window: 0xFFFF,
            st,
        };
        sift_afilt_reset(af, init, io_cold);
    }
}
struct AfiltBufs<'a> {
    order: &'a mut [c_int],
    cur: &'a mut [c_int],
    seg_start: &'a mut [c_int],
    seg_end: &'a mut [c_int],
    st: &'a mut [SiftConjunctState],
}
fn borrow_bufs(af: &mut SiftAdaptiveFilter) -> Option<AfiltBufs<'_>> {
    let n = af.n.max(0) as usize;
    if n == 0
        || af.order.is_null()
        || af.cur.is_null()
        || af.seg_start.is_null()
        || af.seg_end.is_null()
        || af.st.is_null()
    {
        return None;
    }
    Some(unsafe {
        AfiltBufs {
            order: c_slice_mut(af.order, n),
            cur: c_slice_mut(af.cur, n),
            seg_start: c_slice_mut(af.seg_start, n),
            seg_end: c_slice_mut(af.seg_end, n),
            st: c_slice_mut(af.st, n),
        }
    })
}
pub unsafe fn sift_afilt_reset(
    af: *mut SiftAdaptiveFilter,
    init: *const SiftConjunctInit,
    io_cold: bool,
) {
    unsafe {
        let Some(af_ref) = af.as_mut() else {
            return;
        };
        af_ref.io_cold = io_cold;
        af_ref.explore_cursor = 0;
        af_ref.explore_slot = -1;
        af_ref.granules_seen = 0;
        af_ref.n_reorders = 0;
        af_ref.window = 0xFFFF;
        let n = af_ref.n.max(0) as usize;
        let inits = c_slice(init, n);
        if inits.is_empty() {
            return;
        }
        let Some(bufs) = borrow_bufs(af_ref) else {
            return;
        };
        for (i, ci) in inits.iter().enumerate() {
            bufs.st[i] = SiftConjunctState {
                col: ci.col,
                barrier_group: ci.barrier_group,
                pass: ci.pass_prior.clamp(0.001, 0.99),
                cpu: ci.cpu_ns_row,
                io: ci.io_bytes_row,
                ..SiftConjunctState::default()
            };
            bufs.order[i] = i as i32;
        }
        let mut i = 0usize;
        while let Some(first) = bufs.st[..n].get(i) {
            let j = if first.barrier_group == 0 {
                i + 1
                    + bufs.st[i + 1..n]
                        .iter()
                        .take_while(|s| s.barrier_group == 0)
                        .count()
            } else {
                i + 1
            };
            bufs.seg_start[i..j].fill(i as i32);
            bufs.seg_end[i..j].fill(j as i32);
            i = j;
        }
        let mut ignored = 0u32;
        reorder_and_cluster(
            bufs.st,
            bufs.order,
            bufs.seg_end,
            io_cold,
            1.0,
            &mut ignored,
        );
        bufs.cur.copy_from_slice(bufs.order);
    }
}
pub unsafe fn sift_afilt_order(af: *const SiftAdaptiveFilter) -> *const c_int {
    unsafe { af.as_ref() }.map_or(ptr::null(), |f| f.cur.cast_const())
}
pub unsafe fn sift_afilt_sample_cpu(af: *const SiftAdaptiveFilter) -> bool {
    let Some(f) = (unsafe { af.as_ref() }) else {
        return false;
    };
    f.granules_seen < AFILT_WARMUP || f.granules_seen.is_multiple_of(AFILT_SAMPLE)
}
pub unsafe fn sift_afilt_record(
    af: *mut SiftAdaptiveFilter,
    slot: c_int,
    rows_in: u32,
    rows_out: u32,
    cpu_ns: f64,
    io_bytes: u32,
    granule_rows: u32,
) {
    unsafe {
        let Some(af_ref) = af.as_mut() else {
            return;
        };
        if slot < 0 || slot >= af_ref.n || rows_in == 0 || af_ref.st.is_null() {
            return;
        }
        let s = &mut *af_ref.st.add(slot as usize);
        let blend = |old: f64, sample: f64, seen: bool| {
            if seen {
                old + AFILT_ALPHA * (sample - old)
            } else {
                sample
            }
        };
        let r_in = f64::from(rows_in);
        s.pass = blend(s.pass, f64::from(rows_out) / r_in, s.seen);
        if cpu_ns > 0.0 {
            s.cpu = blend(s.cpu, cpu_ns / r_in, s.seen_cpu);
            s.seen_cpu = true;
        }
        if io_bytes > 0 && granule_rows > 0 {
            s.io = blend(s.io, f64::from(io_bytes) / f64::from(granule_rows), s.seen);
        }
        s.seen = true;
        s.total_rows_in += u64::from(rows_in);
        s.total_rows_out += u64::from(rows_out);
    }
}
pub unsafe fn sift_afilt_skipped(af: *mut SiftAdaptiveFilter, slot: c_int) {
    unsafe {
        let Some(af_ref) = af.as_mut() else {
            return;
        };
        if slot < 0 || slot >= af_ref.n || af_ref.st.is_null() {
            return;
        }
        (*af_ref.st.add(slot as usize)).total_skipped += 1;
    }
}
pub unsafe fn sift_afilt_dense(af: *const SiftAdaptiveFilter) -> bool {
    let Some(f) = (unsafe { af.as_ref() }) else {
        return false;
    };
    f.window.count_ones() * 2 >= AFILT_WINDOW
}
pub unsafe fn sift_afilt_granule_done(af: *mut SiftAdaptiveFilter, survived: bool) {
    let Some(af_ref) = (unsafe { af.as_mut() }) else {
        return;
    };
    af_ref.window = (af_ref.window << 1) | u32::from(survived);
    af_ref.granules_seen += 1;
    af_ref.explore_slot = -1;
    let (granules_seen, io_cold) = (af_ref.granules_seen, af_ref.io_cold);
    let (mut n_reorders, mut explore_cursor) = (af_ref.n_reorders, af_ref.explore_cursor);
    let mut explore_slot = -1;
    if let Some(bufs) = borrow_bufs(af_ref) {
        let n = bufs.st.len();
        let should_resort = granules_seen == AFILT_WARMUP
            || (granules_seen > AFILT_WARMUP
                && (granules_seen - AFILT_WARMUP).is_multiple_of(AFILT_EPOCH));
        if should_resort {
            reorder_and_cluster(
                bufs.st,
                bufs.order,
                bufs.seg_end,
                io_cold,
                AFILT_HYSTERESIS,
                &mut n_reorders,
            );
        }
        bufs.cur.copy_from_slice(bufs.order);
        if n > 1 && granules_seen.is_multiple_of(AFILT_EXPLORE) {
            let start_cur = explore_cursor.max(0) as usize;
            for k in 0..n {
                let pos = (start_cur + k) % n;
                let front = bufs.seg_start[pos] as usize;
                if bufs.st[bufs.order[pos] as usize].barrier_group == 0 && pos != front {
                    explore_cursor = ((pos + 1) % n) as i32;
                    let moved = bufs.order[pos];
                    bufs.cur[front + 1..=pos].copy_from_slice(&bufs.order[front..pos]);
                    bufs.cur[front] = moved;
                    explore_slot = moved;
                    break;
                }
            }
        }
    }
    af_ref.n_reorders = n_reorders;
    af_ref.explore_cursor = explore_cursor;
    af_ref.explore_slot = explore_slot;
}
