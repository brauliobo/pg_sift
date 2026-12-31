use crate::abi::sift_types::CSiftPartSpec;
use crate::c::{sift_host_hash_bytes, sift_host_hash_u32_ext};
use crate::f2::storage::abi::base::CColIn;
use crate::f2::storage::abi::granule::{CChunkOpts, CChunkRef, CStringInfoData};
use crate::f2::storage::abi::granule_gp::{
    SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CHINT_AUTO, SIFT_CHINT_UUID, SIFT_TIER_WARM_L1,
};
use crate::f2::storage::common::col_f8_key;
use crate::f2::storage::granule::enc::{chunk_put_impl, sb_free, sb_init};
use crate::f2::storage::l0::rowbuf::{
    CRowBuf, SIFT_CHINT_ASTEXT, rowbuf_is_child, rowbuf_is_group, sift_r3_rb_chunk_put_tids_try,
};
use crate::f2::storage::l0::rowbuf_reorder::sift_rowbuf_permute;
use core::cmp::Ordering;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_f2_l0::cluster_order::{
    AxisValues, ClusterOrderPlan, ClusterRows, compute_group_stats, hilbert_pos, perm_change_flags,
    sample_rank_scaled_val,
};
pub(super) use sift_f2_l0::cluster_order::{
    ClusterKind, SIFT_CLUSTER_HASH_SLOTS, SIFT_CLUSTER_MAX_COLS, SIFT_CLUSTER_MAX_NDV, SIFT_CLUSTER_MIN_ROWS,
    SIFT_CLUSTER_MIN_RUN, SIFT_CLUSTER_MIN_SCORE, SIFT_CLUSTER_MORTON_MIN_NDV, SIFT_CLUSTER_MORTON_SAMPLE,
    SIFT_CLUSTER_MORTON3_MAX, SIFT_CLUSTER_PROBES, SIFT_CLUSTER_PRUNE_WEIGHT, SIFT_CLUSTER_RANKS, SIFT_CLUSTER_REPROBE,
    SIFT_CLUSTER_SAMPLE,
};
use sift_f2_l0::rowbuf::cmp_f8;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

pub(super) struct ClusterPlan<'a> {
    pub(super) rb: &'a CRowBuf,
    pub(super) spec: &'a CSiftPartSpec,
    pub(super) kind: ClusterKind,
    pub(super) ncols: usize,
    pub(super) g0: usize,
    pub(super) cols: [usize; SIFT_CLUSTER_MAX_COLS],
    pub(super) hilbert: &'a [u32],
    pub(super) morton: &'a [u64],
}

#[inline]
unsafe fn column<T>(rb: &CRowBuf, cols: *const *mut T, c: usize) -> &[T] {
    unsafe { opt_slice(opt_slice(cols, rb.ncols as usize)[c], rb.n as usize) }
}

enum ColSlice<'a> {
    Int(&'a [bool], &'a [i64]),
    Float(&'a [bool], &'a [f64]),
    Str(&'a [bool], &'a [*const c_char], &'a [u32]),
}

impl ColSlice<'_> {
    #[inline]
    fn cmp_at(&self, r1: c_int, r2: c_int) -> Ordering {
        let (a, b) = (r1 as usize, r2 as usize);
        match *self {
            ColSlice::Int(nu, v) => {
                let (n1, n2) = (nu[a], nu[b]);
                if n1 | n2 { n1.cmp(&n2) } else { v[a].cmp(&v[b]) }
            }
            ColSlice::Float(nu, v) => {
                let (n1, n2) = (nu[a], nu[b]);
                if n1 | n2 { n1.cmp(&n2) } else { cmp_f8(v[a], v[b]) }
            }
            ColSlice::Str(nu, s, l) => {
                let (n1, n2) = (nu[a], nu[b]);
                if n1 | n2 {
                    n1.cmp(&n2)
                } else {
                    unsafe {
                        opt_slice(s[a].cast::<u8>(), l[a] as usize).cmp(opt_slice(s[b].cast::<u8>(), l[b] as usize))
                    }
                }
            }
        }
    }
}

struct RowBufView<'a> {
    cols: Vec<ColSlice<'a>>,
    sort_cols: &'a [u16],
    tids: &'a [u64],
}

impl<'a> RowBufView<'a> {
    fn new(rb: &'a CRowBuf, spec: &'a CSiftPartSpec) -> Self {
        unsafe {
            let ncols = rb.ncols as usize;
            let kinds = opt_slice(rb.kinds, ncols);
            let mut cols = Vec::with_capacity(ncols);
            for (c, &kind) in kinds.iter().enumerate() {
                let nu = column(rb, rb.isnull, c);
                cols.push(if kind == SIFT_CELL_INT as i32 {
                    ColSlice::Int(nu, column(rb, rb.i, c))
                } else if kind == SIFT_CELL_F8 as i32 {
                    ColSlice::Float(nu, column(rb, rb.f, c))
                } else {
                    ColSlice::Str(nu, column(rb, rb.s, c), column(rb, rb.slen, c))
                });
            }
            Self {
                cols,
                sort_cols: opt_slice(spec.sort_cols, spec.nsort as usize),
                tids: opt_slice(rb.tid, rb.n as usize),
            }
        }
    }
}

impl ClusterRows for RowBufView<'_> {
    #[inline]
    fn same_cell(&self, col: usize, r1: c_int, r2: c_int) -> bool {
        self.cols[col].cmp_at(r1, r2) == Ordering::Equal
    }
    #[inline]
    fn cell_cmp(&self, col: usize, r1: c_int, r2: c_int) -> Ordering {
        self.cols[col].cmp_at(r1, r2)
    }
    #[inline]
    fn same_group(&self, r1: c_int, r2: c_int) -> bool {
        self.sort_cols.iter().all(|&col| self.same_cell(usize::from(col), r1, r2))
    }
    #[inline]
    fn tid_cmp(&self, r1: c_int, r2: c_int) -> Ordering {
        self.tids[r1 as usize].cmp(&self.tids[r2 as usize])
    }
    #[inline]
    fn axis_values(&self, col: usize) -> AxisValues<'_> {
        match self.cols[col] {
            ColSlice::Int(nulls, vals) => AxisValues::Int { nulls, vals },
            ColSlice::Float(nulls, vals) => AxisValues::Float { nulls, vals },
            ColSlice::Str(..) => AxisValues::Other,
        }
    }
}

pub(super) fn order_rows(p: &ClusterPlan<'_>, perm: &mut [c_int], limit: usize) {
    let view = RowBufView::new(p.rb, p.spec);
    let plan =
        ClusterOrderPlan { kind: p.kind, ncols: p.ncols, g0: p.g0, cols: p.cols, hilbert: p.hilbert, morton: p.morton };
    plan.order_rows(&view, perm, limit);
}

fn cell_hash(rb: &CRowBuf, c: usize, r: usize) -> u64 {
    unsafe {
        if column(rb, rb.isnull, c)[r] {
            return 0x9E37_79B9_7F4A_7C15u64;
        }
        let kind = opt_slice(rb.kinds, rb.ncols as usize)[c];
        if kind == SIFT_CELL_INT as i32 {
            let v = column(rb, rb.i, c)[r];
            let seed = (v >> 32) as u64;
            return sift_host_hash_u32_ext(v as u32, seed) | 1;
        }
        if kind == SIFT_CELL_F8 as i32 {
            let v = (column(rb, rb.f, c)[r]).to_bits();
            return sift_host_hash_u32_ext(v as u32, v >> 32) | 1;
        }
        let s = column(rb, rb.s, c)[r];
        let sl = (column(rb, rb.slen, c)[r]) as usize;
        ((sift_host_hash_bytes(s.cast::<u8>(), sl) as u64) << 1) | 1
    }
}

fn sample_ndv(rb: &CRowBuf, c: usize) -> c_int {
    let mut seen = [0u64; SIFT_CLUSTER_HASH_SLOTS];
    let sn = (rb.n as usize).min(SIFT_CLUSTER_SAMPLE);
    let mut ndv = 0;
    for i in 0..sn {
        if ndv > SIFT_CLUSTER_MAX_NDV {
            break;
        }
        let r = ((i as u64) * (rb.n as u64) / (sn as u64)) as usize;
        let h = cell_hash(rb, c, r);
        let mut slot = ((h >> 7) as usize) % SIFT_CLUSTER_HASH_SLOTS;
        while seen[slot] != 0 && seen[slot] != h {
            slot = (slot + 1) % SIFT_CLUSTER_HASH_SLOTS;
        }
        if seen[slot] == 0 {
            seen[slot] = h;
            ndv += 1;
        }
    }
    ndv
}

fn clusterable(rb: &CRowBuf, spec: &CSiftPartSpec, c: usize) -> bool {
    unsafe {
        if rowbuf_is_child(rb, c)
            || rowbuf_is_group(rb, c)
            || (!spec.hints.is_null()
                && (opt_slice(spec.hints, rb.ncols as usize)[c] & !SIFT_CHINT_ASTEXT) == SIFT_CHINT_UUID)
        {
            return false;
        }
        !opt_slice(spec.sort_cols, spec.nsort as usize).iter().any(|&col| usize::from(col) == c)
    }
}

pub(super) fn low_cardinality_cols(
    rb: &CRowBuf,
    spec: &CSiftPartSpec,
    ndv_cap: c_int,
    cols: &mut [usize; SIFT_CLUSTER_MAX_COLS],
) -> usize {
    let mut ndv = [0i32; SIFT_CLUSTER_MAX_COLS];
    let mut k = 0usize;
    for c in 0..rb.ncols as usize {
        if !clusterable(rb, spec, c) {
            continue;
        }
        let d = sample_ndv(rb, c);
        if d < 2 || d > ndv_cap || (k == SIFT_CLUSTER_MAX_COLS && d >= ndv[k - 1]) {
            continue;
        }
        let mut j = if k < SIFT_CLUSTER_MAX_COLS {
            let cur = k;
            k += 1;
            cur
        } else {
            k - 1
        };
        while j > 0 && ndv[j - 1] > d {
            ndv[j] = ndv[j - 1];
            cols[j] = cols[j - 1];
            j -= 1;
        }
        ndv[j] = d;
        cols[j] = c;
    }
    k
}

#[inline]
fn numeric_col(rb: &CRowBuf, c: usize) -> AxisValues<'_> {
    unsafe {
        let kind = opt_slice(rb.kinds, rb.ncols as usize)[c];
        if kind == SIFT_CELL_INT as i32 {
            AxisValues::Int { nulls: column(rb, rb.isnull, c), vals: column(rb, rb.i, c) }
        } else if kind == SIFT_CELL_F8 as i32 {
            AxisValues::Float { nulls: column(rb, rb.isnull, c), vals: column(rb, rb.f, c) }
        } else {
            AxisValues::Other
        }
    }
}

fn sample_column(rb: &CRowBuf, c: usize, sn: usize) -> Vec<i64> {
    let mut sample = Vec::with_capacity(sn);
    let n = rb.n as u64;
    let sn64 = sn as u64;
    match numeric_col(rb, c) {
        AxisValues::Int { nulls, vals } => {
            for i in 0..sn {
                let r = ((i as u64) * n / sn64) as usize;
                if !nulls[r] {
                    sample.push(vals[r]);
                }
            }
        }
        AxisValues::Float { nulls, vals } => {
            for i in 0..sn {
                let r = ((i as u64) * n / sn64) as usize;
                if !nulls[r] {
                    sample.push(col_f8_key(vals[r]));
                }
            }
        }
        AxisValues::Other => {}
    }
    sample.sort_unstable();
    sample
}

fn fill_column_ranks(rb: &CRowBuf, c: usize, sample: &[i64], max_rank: u32, dst: &mut [u32]) {
    match numeric_col(rb, c) {
        AxisValues::Int { nulls, vals } => {
            for (r, d) in dst.iter_mut().enumerate() {
                let is_null = nulls[r];
                *d = sample_rank_scaled_val(is_null, if is_null { 0 } else { vals[r] }, sample, max_rank);
            }
        }
        AxisValues::Float { nulls, vals } => {
            for (r, d) in dst.iter_mut().enumerate() {
                let is_null = nulls[r];
                *d = sample_rank_scaled_val(is_null, if is_null { 0 } else { col_f8_key(vals[r]) }, sample, max_rank);
            }
        }
        AxisValues::Other => dst.fill(max_rank),
    }
}

pub(super) fn curve_cols(rb: &CRowBuf, spec: &CSiftPartSpec, cols: &mut [usize; SIFT_CLUSTER_MAX_COLS]) -> bool {
    let mut k = 0;
    for pass in 0..2 {
        for c in 0..rb.ncols as usize {
            if k >= 2 {
                break;
            }
            let first = spec.time_col > 0 && c == (spec.time_col - 1) as usize;
            let kind = unsafe { opt_slice(rb.kinds, rb.ncols as usize)[c] };
            if (kind != SIFT_CELL_INT as i32 && kind != SIFT_CELL_F8 as i32)
                || !clusterable(rb, spec, c)
                || first != (pass == 0)
            {
                continue;
            }
            if sample_ndv(rb, c) > SIFT_CLUSTER_MAX_NDV {
                cols[k] = c;
                k += 1;
            }
        }
    }
    k == 2
}

pub(super) fn curve_positions(rb: &CRowBuf, cols: &[usize]) -> Vec<u32> {
    let n = rb.n as usize;
    let sn = n.min(SIFT_CLUSTER_SAMPLE);
    let mut pos = vec![0u32; n];
    let mut xy = vec![0u32; n];
    for (k, &col) in cols.iter().enumerate().take(2) {
        let sample = sample_column(rb, col, sn);
        if k == 0 {
            fill_column_ranks(rb, col, &sample, SIFT_CLUSTER_RANKS - 1, &mut xy);
        } else {
            fill_column_ranks(rb, col, &sample, SIFT_CLUSTER_RANKS - 1, &mut pos);
            for (p, &x) in pos.iter_mut().zip(&xy) {
                *p = hilbert_pos(x, *p);
            }
        }
    }
    pos
}

pub(super) fn morton_cols(
    rb: &CRowBuf,
    spec: &CSiftPartSpec,
    orig_kinds: *const c_int,
    cols: &mut [usize; SIFT_CLUSTER_MAX_COLS],
) -> usize {
    unsafe {
        let mut ndv = [0i32; SIFT_CLUSTER_MAX_COLS];
        let mut is_time = [false; SIFT_CLUSTER_MAX_COLS];
        let mut k = 0usize;
        for c in 0..rb.ncols as usize {
            let ok = if !orig_kinds.is_null() {
                opt_slice(orig_kinds, rb.ncols as usize)[c]
            } else {
                opt_slice(rb.kinds, rb.ncols as usize)[c]
            };
            let rk = opt_slice(rb.kinds, rb.ncols as usize)[c];
            if (ok != SIFT_CELL_INT as i32 && ok != SIFT_CELL_F8 as i32)
                || (rk != SIFT_CELL_INT as i32 && rk != SIFT_CELL_F8 as i32)
                || !clusterable(rb, spec, c)
            {
                continue;
            }
            let d = sample_ndv(rb, c);
            if d < SIFT_CLUSTER_MORTON_MIN_NDV {
                continue;
            }
            let tm = spec.time_col > 0 && c == (spec.time_col - 1) as usize;
            if k == SIFT_CLUSTER_MAX_COLS && !tm && (is_time[k - 1] || d <= ndv[k - 1]) {
                continue;
            }
            let mut j = if k < SIFT_CLUSTER_MAX_COLS {
                let cur = k;
                k += 1;
                cur
            } else {
                k - 1
            };
            while j > 0 {
                let better = if tm { !is_time[j - 1] } else { !is_time[j - 1] && d > ndv[j - 1] };
                if !better {
                    break;
                }
                ndv[j] = ndv[j - 1];
                is_time[j] = is_time[j - 1];
                cols[j] = cols[j - 1];
                j -= 1;
            }
            ndv[j] = d;
            is_time[j] = tm;
            cols[j] = c;
        }
        k
    }
}

pub(super) fn morton_positions(rb: &CRowBuf, cols: &[usize], max_rank: u32) -> (Vec<u64>, Vec<u32>) {
    let n = rb.n as usize;
    let sn = n.min(SIFT_CLUSTER_MORTON_SAMPLE);
    let ncols = cols.len();
    let mut ranks = vec![0u32; n * ncols];
    for (k, &col) in cols.iter().enumerate() {
        let sample = sample_column(rb, col, sn);
        fill_column_ranks(rb, col, &sample, max_rank, &mut ranks[k * n..(k + 1) * n]);
    }
    let pos = sift_f2_l0::cluster_order::morton_positions(&ranks, n, ncols).collect::<Vec<_>>();
    (pos, ranks)
}

pub(super) fn measure_pruning(
    rb: &CRowBuf,
    cols: &[usize],
    ranks: &[u32],
    max_rank: u32,
    perm: Option<&[c_int]>,
    g0: usize,
) -> f64 {
    let n = rb.n as usize;
    let ng = n.div_ceil(g0);
    let ncols = cols.len();
    if ng <= 1 || ncols == 0 || max_rank == 0 {
        return 1.0;
    }
    let mut sum = 0.0f64;
    for (k, &c) in cols.iter().enumerate() {
        let nulls = unsafe { column(rb, rb.isnull, c) };
        let rk = &ranks[k * n..(k + 1) * n];
        for g in 0..ng {
            let lo = g * g0;
            let hi = (lo + g0).min(n);
            let mut rmin = max_rank;
            let (mut rmax, mut any) = (0u32, false);
            for i in lo..hi {
                let r = match perm {
                    Some(pm) => pm[i] as usize,
                    None => i,
                };
                if nulls[r] {
                    continue;
                }
                if !any {
                    rmin = rk[r];
                    rmax = rk[r];
                    any = true;
                } else {
                    rmin = rmin.min(rk[r]);
                    rmax = rmax.max(rk[r]);
                }
            }
            if any {
                sum += ((rmax - rmin) as f64) / (max_rank as f64);
            }
        }
    }
    sum / ((ng * ncols) as f64)
}

pub(super) fn measure_cols(
    rb: &CRowBuf,
    spec: &CSiftPartSpec,
    cols: &[usize],
    perm: Option<&[c_int]>,
    off: usize,
    n: usize,
) -> Result<u64, SiftError> {
    unsafe {
        let opt = CChunkOpts {
            tier: SIFT_TIER_WARM_L1,
            alg: spec.compress_alg,
            dict: ptr::null(),
            fsst: ptr::null(),
            cdict: ptr::null(),
            framed: false,
            framed_large: false,
            _pad: [0; 6],
        };
        let mut s = CStringInfoData { data: ptr::null_mut(), len: 0, maxlen: 0, cursor: 0, pad: 0 };
        sb_init(&mut s)?;
        let res: Result<u64, SiftError> = (|| {
            let mut tid = vec![0u64; n];
            for (i, slot) in tid.iter_mut().enumerate() {
                let r = match perm {
                    Some(pm) => pm[off + i] as usize,
                    None => off + i,
                };
                *slot = opt_slice(rb.tid, rb.n as usize)[r];
            }
            let mut rf = CChunkRef::default();
            sift_r3_rb_chunk_put_tids_try(&mut s, tid.as_ptr(), n as i32, &mut rf, &opt)?;
            let mut iv = vec![0i64; n];
            let mut fv = vec![0.0f64; n];
            let mut sv = vec![ptr::null::<c_char>(); n];
            let mut slen = vec![0u32; n];
            let mut isnull = vec![false; n];
            for &c in cols {
                let kind = opt_slice(rb.kinds, rb.ncols as usize)[c];
                for i in 0..n {
                    let r = match perm {
                        Some(pm) => pm[off + i] as usize,
                        None => off + i,
                    };
                    isnull[i] = column(rb, rb.isnull, c)[r];
                    if kind == SIFT_CELL_INT as i32 {
                        iv[i] = column(rb, rb.i, c)[r];
                    } else if kind == SIFT_CELL_F8 as i32 {
                        fv[i] = column(rb, rb.f, c)[r];
                    } else {
                        sv[i] = column(rb, rb.s, c)[r];
                        slen[i] = column(rb, rb.slen, c)[r];
                    }
                }
                let raw_h =
                    if !spec.hints.is_null() { opt_slice(spec.hints, rb.ncols as usize)[c] } else { SIFT_CHINT_AUTO };
                let key_leaf = !spec.key_leaf.is_null() && opt_slice(spec.key_leaf, rb.ncols as usize)[c];
                let col = CColIn {
                    kind,
                    _pad0: 0,
                    i: iv.as_ptr(),
                    f: fv.as_ptr(),
                    s: sv.as_ptr(),
                    slen: slen.as_ptr(),
                    isnull: isnull.as_ptr(),
                    tag: ptr::null(),
                    hint: raw_h & !SIFT_CHINT_ASTEXT,
                    _pad1: u8::from(key_leaf),
                    scale: if !spec.scales.is_null() { opt_slice(spec.scales, rb.ncols as usize)[c] as i8 } else { 0 },
                    _pad2: 0,
                    group1: 0,
                    _pad3: 0,
                    eoff: ptr::null(),
                    _res0: ptr::null(),
                    _res1: ptr::null(),
                    dcode: ptr::null(),
                    pdict: ptr::null(),
                    astext: !spec.hints.is_null() && (raw_h & SIFT_CHINT_ASTEXT) != 0,
                    _tail: [0; 15],
                };
                let mut cref = CChunkRef::default();
                chunk_put_impl(&mut s, &col, n as i32, &mut cref, &opt)?;
            }
            Ok(s.len as u64)
        })();
        sb_free(&mut s);
        res
    }
}

pub(super) fn group_stats(rb: &CRowBuf, spec: &CSiftPartSpec) -> (usize, usize, usize, usize) {
    let view = RowBufView::new(rb, spec);
    compute_group_stats(rb.n as usize, |a, b| view.same_group(a, b))
}

pub(super) fn perm_apply(rb: &mut CRowBuf, perm: &[c_int], g0: usize, cross_out: *mut bool) -> bool {
    let (any_moved, cross) = perm_change_flags(perm, g0);
    unsafe {
        if any_moved {
            sift_rowbuf_permute(core::ptr::from_mut(rb).cast(), perm.as_ptr());
        }
        sift_pg_base::guard::write_opt(cross_out, cross);
    }
    any_moved
}
