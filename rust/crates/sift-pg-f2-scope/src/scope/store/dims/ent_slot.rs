use crate::f2::cube::abi::SiftScopeTailC;
use crate::scope::store::list::lineage::opt_some_slice;
use crate::scope::store::map_cells::CSiftStrCell;
use crate::scope::store::state::opt_slice;
use core::slice;
use sift_f2_scope_store::dims_decode::{
    decode_arr_flags_coded, decode_dict_dim_coded_rows, decode_int_dim_rows,
    decode_key_exists_rows, match_flag_bits, slab_arr_flags_tags_exact, slab_dict_tags_exact,
    zones_key_exists_selective,
};
use sift_f2_scope_store::ent_slot_alg::{
    LeafShapeAcc, TailRow, ZoneStep, bisect_slot_range, dedup_nonnull_i64,
    extract_replaced_granule_rows, mark_dead_flags, match_single_day_measures,
    rewrite_overflow_nulls, select_tail_ring_topk, u16_in_sorted,
};
use sift_f2_scope_store::over_exec::scale_time;
pub(crate) unsafe fn sift_rs_f2b_decode_int_dim(
    vals: *const i64,
    nulls: *const bool,
    nr: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        decode_int_dim_rows(
            opt_slice(vals, nr as usize),
            opt_slice(nulls, nr as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}
pub(crate) unsafe fn sift_rs_f2b_decode_dict_coded(
    codes: *const u32,
    nulls: *const bool,
    nr: u32,
    cmap: *const i64,
    ndict: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        decode_dict_dim_coded_rows(
            opt_slice(codes, nr as usize),
            opt_slice(nulls, nr as usize),
            opt_slice(cmap, ndict as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}
pub(crate) unsafe fn sift_rs_f2b_decode_key_exists(
    kp: *const bool,
    pnl: *const bool,
    nr: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        decode_key_exists_rows(
            opt_slice(kp, nr as usize),
            opt_some_slice(pnl, nr as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}
pub(crate) unsafe fn sift_rs_f2b_match_flag_bits(
    s: *const u8,
    len: u32,
    fstr: *const *const u8,
    flen: *const u32,
    nf: u8,
) -> u8 {
    unsafe {
        let target = opt_slice(s, len as usize);
        let nf_u = usize::from(nf).min(3);
        let mut flags: [Option<&[u8]>; 3] = [None; 3];
        for (b, slot) in flags.iter_mut().take(nf_u).enumerate() {
            let p = *fstr.add(b);
            if !p.is_null() {
                *slot = Some(opt_slice(p, *flen.add(b) as usize));
            }
        }
        match_flag_bits(target, &flags[..nf_u])
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_decode_arr_flags_coded(
    eoff: *const u32,
    nr: u32,
    codes: *const u32,
    cnull: *const bool,
    ne: u32,
    fbit: *const u8,
    ndict: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        decode_arr_flags_coded(
            slice::from_raw_parts(eoff, (nr as usize) + 1),
            opt_slice(codes, ne as usize),
            opt_slice(cnull, ne as usize),
            opt_slice(fbit, ndict as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_decode_arr_flags_cells(
    eoff: *const u32,
    nr: u32,
    cells: *const CSiftStrCell,
    ne: u32,
    fstr: *const *const u8,
    flen: *const u32,
    nf: u8,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        let eo = slice::from_raw_parts(eoff, (nr as usize) + 1);
        let cs = opt_slice(cells, ne as usize);
        let nf_u = usize::from(nf).min(3);
        let mut flags: [Option<&[u8]>; 3] = [None; 3];
        for (b, slot) in flags.iter_mut().take(nf_u).enumerate() {
            let p = *fstr.add(b);
            if !p.is_null() {
                *slot = Some(opt_slice(p, *flen.add(b) as usize));
            }
        }
        let sel = opt_some_slice(at, nsel as usize);
        let dst = slice::from_raw_parts_mut(out, nsel as usize);
        for (i, d) in dst.iter_mut().enumerate() {
            let row = sel.map_or(i, |a| usize::from(a[i]));
            let mut m = 0u8;
            for c in &cs[eo[row] as usize..eo[row + 1] as usize] {
                if !c.isnull {
                    m |= match_flag_bits(
                        opt_slice(c.p.cast::<u8>(), c.len as usize),
                        &flags[..nf_u],
                    );
                }
            }
            *d = i64::from(m);
        }
    }
}
pub(crate) unsafe fn sift_rs_f2b_dim_slab_dict_exact(tags: *const u8, nrows: u32) -> bool {
    slab_dict_tags_exact(unsafe { opt_slice(tags, nrows as usize) })
}
pub(crate) unsafe fn sift_rs_f2b_dim_slab_arr_exact(
    nrows: u32,
    estart: *const u32,
    ptags: *const u8,
    etags: *const u8,
) -> bool {
    if nrows == 0 {
        return true;
    }
    unsafe {
        let es = slice::from_raw_parts(estart, (nrows as usize) + 1);
        let ne = es[nrows as usize] as usize;
        slab_arr_flags_tags_exact(
            nrows as usize,
            es,
            opt_some_slice(ptags, nrows as usize),
            opt_some_slice(etags, ne),
        )
    }
}
pub(crate) unsafe fn sift_rs_f2b_dim_kex_selective(
    nrows: *const u16,
    zflags: *const u32,
    n: u32,
) -> bool {
    unsafe {
        zones_key_exists_selective(opt_slice(nrows, n as usize), opt_slice(zflags, n as usize))
    }
}
pub(crate) unsafe fn sift_rs_f2b_tail_ring_topk(
    vals: *const i64,
    nulls: *const u8,
    nrows: u32,
    max: u32,
    out: *mut SiftScopeTailC,
) -> u32 {
    unsafe {
        if nrows == 0 || max == 0 {
            return 0;
        }
        let (vs, nls) = (
            opt_slice(vals, nrows as usize),
            opt_slice(nulls, nrows as usize),
        );
        let cap = (nrows as usize).min(max as usize);
        let mut tmp = vec![TailRow::default(); cap];
        let n = select_tail_ring_topk(vs, nls, max as usize, &mut tmp);
        let dst = slice::from_raw_parts_mut(out, n);
        for (d, s) in dst.iter_mut().zip(tmp.iter().take(n)) {
            d.time = s.time;
            d.row_ord = s.row;
            d.pad0 = 0;
        }
        n as u32
    }
}
pub(crate) unsafe fn sift_rs_f2b_dedup_nonnull_i64(
    vals: *const i64,
    nulls: *const u8,
    n: u32,
    out: *mut i64,
) -> u32 {
    unsafe {
        if n == 0 {
            return 0;
        }
        let uniq = dedup_nonnull_i64(opt_slice(vals, n as usize), opt_slice(nulls, n as usize));
        if !uniq.is_empty() {
            slice::from_raw_parts_mut(out, uniq.len()).copy_from_slice(&uniq);
        }
        uniq.len() as u32
    }
}
pub(crate) unsafe fn sift_rs_f2b_scale_i64_inplace(vals: *mut i64, n: u32, unit: i64) {
    if unit == 1 || n == 0 || vals.is_null() {
        return;
    }
    for v in unsafe { slice::from_raw_parts_mut(vals, n as usize) } {
        *v = scale_time(*v, unit);
    }
}
pub(crate) unsafe fn sift_rs_f2b_has_u16_row(rows: *const u16, n: u32, row: u32) -> bool {
    u16_in_sorted(unsafe { opt_slice(rows, n as usize) }, row)
}
pub(crate) unsafe fn sift_rs_f2b_mark_dead_flags(
    ords: *const u16,
    nd: u32,
    flags: *mut u8,
    nrows: u32,
) {
    if nrows == 0 {
        return;
    }
    unsafe {
        mark_dead_flags(
            opt_slice(ords, nd as usize),
            slice::from_raw_parts_mut(flags, nrows as usize),
        );
    }
}
pub(crate) unsafe fn sift_rs_f2b_rewrite_overflow_nulls(
    orig_null: *const u8,
    tags: *const u8,
    nrows: u32,
    at: *const u16,
    nsel: u32,
    out: *mut u8,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        rewrite_overflow_nulls(
            opt_slice(orig_null, nsel as usize),
            opt_slice(tags, nrows as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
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
    cur.include(ZoneStep {
        nrows,
        nnull,
        flags: zflags,
        min: zmin,
        max: zmax,
    });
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
#[allow(clippy::too_many_arguments)]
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
    phys_g_out: *mut u32,
) -> bool {
    unsafe {
        if n == 0 || slots_base.is_null() {
            return false;
        }
        let ord = if slot_order.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(slot_order, n as usize))
        };
        let found = bisect_slot_range(n as usize, gidx, |mid| {
            let idx = ord.map_or(mid, |o| o[mid] as usize);
            let p = slots_base.add(idx * slot_stride);
            let base = p.add(base_off).cast::<u32>().read();
            let ng = p.add(ng_off).cast::<u32>().read();
            let pf = p.add(phys_first_off).cast::<u32>().read();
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
pub(crate) unsafe fn sift_rs_f2b_extract_replaced_rows(
    replaced: *const u64,
    nreplaced: u32,
    g: u32,
    out: *mut u16,
    cap: u32,
) -> u32 {
    unsafe {
        extract_replaced_granule_rows(
            opt_slice(replaced, nreplaced as usize),
            g,
            slice::from_raw_parts_mut(out, cap as usize),
        ) as u32
    }
}
pub(crate) unsafe fn sift_rs_f2b_match_single_day_meas(
    scope_phys: *const i32,
    nmeas: u32,
    cube_leaves: *const u16,
    ncube_meas: u32,
    out_idx: *mut i32,
) -> bool {
    unsafe {
        match_single_day_measures(
            opt_slice(scope_phys, nmeas as usize),
            opt_slice(cube_leaves, ncube_meas as usize),
            slice::from_raw_parts_mut(out_idx, nmeas as usize),
        )
    }
}
