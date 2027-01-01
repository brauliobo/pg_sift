use crate::f2::cube::abi::SiftScopeTailC;

use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::state::opt_slice;
use sift_f2_scope_store::dims_decode::{match_flag_bits, slab_dict_tags_exact, zones_key_exists_selective};
use sift_f2_scope_store::ent_slot_alg::{
    LeafShapeAcc, TailRow, ZoneStep, bisect_slot_range, extract_replaced_granule_rows, mark_dead_flags,
    match_single_day_measures, select_tail_ring_topk, u16_in_sorted,
};
use sift_f2_scope_store::over_exec::scale_time;
pub(crate) unsafe fn decode_flags(
    offsets: &[u32],
    cells: &[CSiftStrCell],
    flags: &[Option<&[u8]>],
    sel: Option<&[u16]>,
    dst: &mut [i64],
) {
    for (i, d) in dst.iter_mut().enumerate() {
        let row = sel.map_or(i, |a| usize::from(a[i]));
        let mut bits = 0;
        for cell in &cells[offsets[row] as usize..offsets[row + 1] as usize] {
            if !cell.isnull {
                let bytes = unsafe { opt_slice(cell.p.cast(), cell.len as usize) };
                bits |= match_flag_bits(bytes, flags);
            }
        }
        *d = i64::from(bits);
    }
}
pub(crate) fn sift_rs_f2b_dim_slab_dict_exact(tags: &[u8]) -> bool {
    slab_dict_tags_exact(tags)
}
pub(crate) fn sift_rs_f2b_dim_kex_selective(nrows: &[u16], zflags: &[u32]) -> bool {
    zones_key_exists_selective(nrows, zflags)
}
pub(crate) fn sift_rs_f2b_tail_ring_topk(vals: &[i64], nulls: &[u8], out: &mut [SiftScopeTailC]) -> u32 {
    let mut newest = vec![TailRow::default(); vals.len().min(out.len())];
    let n = select_tail_ring_topk(vals, nulls, out.len(), &mut newest);
    for (d, s) in out.iter_mut().zip(&newest[..n]) {
        *d = SiftScopeTailC { time: s.time, row_ord: s.row, pad0: 0 };
    }
    n as u32
}
pub(crate) fn sift_rs_f2b_scale_i64_inplace(vals: &mut [i64], n: u32, unit: i64) {
    if unit == 1 || n == 0 || vals.is_empty() {
        return;
    }
    for v in vals {
        *v = scale_time(*v, unit);
    }
}
pub(crate) fn sift_rs_f2b_has_u16_row(rows: &[u16], row: u32) -> bool {
    u16_in_sorted(rows, row)
}
pub(crate) fn sift_rs_f2b_mark_dead_flags(ords: &[u16], flags: &mut [u8], nrows: u32) {
    if nrows == 0 {
        return;
    }

    mark_dead_flags(ords, flags);
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CLeafShapeAcc {
    pub nrows: u64,
    pub nnull: u64,
    pub nzones: u64,
    pub nrise: u64,
    pub min: i64,
    pub max: i64,
    pub prev: i64,
    pub has_range: bool,
    pub started: bool,
    pub present: bool,
    pub absent: bool,
    pub pad: u32,
}
pub(crate) fn sift_rs_f2b_leaf_shape_step(
    a: &mut CLeafShapeAcc,
    nrows: u32,
    nnull: u32,
    zflags: u32,
    zmin: i64,
    zmax: i64,
) {
    let mut cur = LeafShapeAcc {
        nrows: a.nrows,
        nnull: a.nnull,
        nzones: a.nzones,
        nrise: a.nrise,
        min: a.min,
        max: a.max,
        prev: a.prev,
        has_range: a.has_range,
        started: a.started,
        present: a.present,
        absent: a.absent,
    };
    cur.include(ZoneStep { nrows, nnull, flags: zflags, min: zmin, max: zmax });
    a.nrows = cur.nrows;
    a.nnull = cur.nnull;
    a.nzones = cur.nzones;
    a.nrise = cur.nrise;
    a.min = cur.min;
    a.max = cur.max;
    a.prev = cur.prev;
    a.has_range = cur.has_range;
    a.started = cur.started;
    a.present = cur.present;
    a.absent = cur.absent;
}
pub(crate) unsafe fn sift_rs_f2b_slot_bisect(
    slots_base: *const u8,
    slot_stride: usize,
    base_off: usize,
    ng_off: usize,
    phys_first_off: usize,
    slot_order: *const i32,
    n: u32,
    gidx: u32,
    slot_idx_out: &mut u32,
    phys_g_out: &mut u32,
) -> bool {
    unsafe {
        if n == 0 || slots_base.is_null() {
            return false;
        }
        let ord =
            if slot_order.is_null() { None } else { Some(sift_pg_base::guard::opt_slice(slot_order, n as usize)) };
        let found = bisect_slot_range(n as usize, gidx, |mid| {
            let idx = ord.map_or(mid, |o| o[mid] as usize);
            let p = slots_base.add(idx * slot_stride);
            let base = p.add(base_off).cast::<u32>().read_unaligned();
            let ng = p.add(ng_off).cast::<u32>().read_unaligned();
            let pf = p.add(phys_first_off).cast::<u32>().read_unaligned();
            (idx, base, ng, pf)
        });
        match found {
            Some((idx, pg)) => {
                *slot_idx_out = idx as u32;
                *phys_g_out = pg;
                true
            }
            None => false,
        }
    }
}
pub(crate) fn sift_rs_f2b_extract_replaced_rows(replaced: &[u64], g: u32, out: &mut [u16]) -> u32 {
    extract_replaced_granule_rows(replaced, g, out) as u32
}
pub(crate) fn sift_rs_f2b_match_single_day_meas(scope_phys: &[i32], cube_leaves: &[u16], out_idx: &mut [i32]) -> bool {
    match_single_day_measures(scope_phys, cube_leaves, out_idx)
}
