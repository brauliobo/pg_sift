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
pub(crate) struct SiftRsF2bDecodeDictCodedArgs {
    pub(crate) nsel: u32,
    pub(crate) out: *mut i64,
}
pub(crate) unsafe fn sift_rs_f2b_decode_dict_coded(
    codes: *const u32,
    nulls: *const bool,
    nr: u32,
    cmap: *const i64,
    ndict: u32,
    at: *const u16,
    SiftRsF2bDecodeDictCodedArgs { nsel, out }: SiftRsF2bDecodeDictCodedArgs,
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
pub(crate) struct SiftRsF2bDecodeArrFlagsCodedArgs {
    pub(crate) eoff: *const u32,
    pub(crate) nr: u32,
    pub(crate) codes: *const u32,
    pub(crate) cnull: *const bool,
    pub(crate) ne: u32,
    pub(crate) fbit: *const u8,
    pub(crate) ndict: u32,
    pub(crate) at: *const u16,
    pub(crate) nsel: u32,
    pub(crate) out: *mut i64,
}
pub(crate) unsafe fn sift_rs_f2b_decode_arr_flags_coded(
    SiftRsF2bDecodeArrFlagsCodedArgs {
        eoff,
        nr,
        codes,
        cnull,
        ne,
        fbit,
        ndict,
        at,
        nsel,
        out,
    }: SiftRsF2bDecodeArrFlagsCodedArgs,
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
pub(crate) struct SiftRsF2bDecodeArrFlagsCellsArgs<'a0, 'a1> {
    pub(crate) eoff: &'a0 [u32],
    pub(crate) cells: &'a1 [CSiftStrCell],
    pub(crate) fstr: *const *const u8,
    pub(crate) flen: *const u32,
    pub(crate) nf: u8,
    pub(crate) at: *const u16,
    pub(crate) nsel: u32,
    pub(crate) out: *mut i64,
}
pub(crate) unsafe fn sift_rs_f2b_decode_arr_flags_cells(
    SiftRsF2bDecodeArrFlagsCellsArgs {
        eoff,
        cells,
        fstr,
        flen,
        nf,
        at,
        nsel,
        out,
    }: SiftRsF2bDecodeArrFlagsCellsArgs<'_, '_>,
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        let eo = eoff;
        let cs = cells;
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
pub(crate) fn sift_rs_f2b_dim_slab_dict_exact(tags: &[u8]) -> bool {
    slab_dict_tags_exact(tags)
}
pub(crate) unsafe fn sift_rs_f2b_dim_slab_arr_exact(
    nrows: u32,
    estart: &[u32],
    ptags: *const u8,
    etags: *const u8,
) -> bool {
    if nrows == 0 {
        return true;
    }
    unsafe {
        let es = estart;
        let ne = es[nrows as usize] as usize;
        slab_arr_flags_tags_exact(
            nrows as usize,
            es,
            opt_some_slice(ptags, nrows as usize),
            opt_some_slice(etags, ne),
        )
    }
}
pub(crate) fn sift_rs_f2b_dim_kex_selective(nrows: &[u16], zflags: &[u32]) -> bool {
    zones_key_exists_selective(nrows, zflags)
}
pub(crate) unsafe fn sift_rs_f2b_tail_ring_topk(
    vals: &[i64],
    nulls: &[u8],
    nrows: u32,
    max: u32,
    out: *mut SiftScopeTailC,
) -> u32 {
    unsafe {
        if nrows == 0 || max == 0 {
            return 0;
        }
        let (vs, nls) = (vals, nulls);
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
pub(crate) unsafe fn sift_rs_f2b_rewrite_overflow_nulls(
    orig_null: &[u8],
    tags: &[u8],

    at: *const u16,
    nsel: u32,
    out: &mut [u8],
) {
    if nsel == 0 {
        return;
    }
    unsafe {
        rewrite_overflow_nulls(orig_null, tags, opt_some_slice(at, nsel as usize), out);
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
pub(crate) struct SiftRsF2bSlotBisectArgs<'a0, 'a1> {
    pub(crate) slots_base: *const u8,
    pub(crate) slot_stride: usize,
    pub(crate) base_off: usize,
    pub(crate) ng_off: usize,
    pub(crate) phys_first_off: usize,
    pub(crate) slot_order: *const i32,
    pub(crate) n: u32,
    pub(crate) gidx: u32,
    pub(crate) slot_idx_out: &'a0 mut u32,
    pub(crate) phys_g_out: &'a1 mut u32,
}
pub(crate) unsafe fn sift_rs_f2b_slot_bisect(
    SiftRsF2bSlotBisectArgs {
        slots_base,
        slot_stride,
        base_off,
        ng_off,
        phys_first_off,
        slot_order,
        n,
        gidx,
        slot_idx_out,
        phys_g_out,
    }: SiftRsF2bSlotBisectArgs<'_, '_>,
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
pub(crate) fn sift_rs_f2b_extract_replaced_rows(replaced: &[u64], g: u32, out: &mut [u16]) -> u32 {
    extract_replaced_granule_rows(replaced, g, out) as u32
}
pub(crate) fn sift_rs_f2b_match_single_day_meas(
    scope_phys: &[i32],
    cube_leaves: &[u16],
    out_idx: &mut [i32],
) -> bool {
    match_single_day_measures(scope_phys, cube_leaves, out_idx)
}
