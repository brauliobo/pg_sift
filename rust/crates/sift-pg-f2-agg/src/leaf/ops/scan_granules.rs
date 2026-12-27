use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::time::{CSiftPreaggQual, CTimeBoundOut};
use crate::scan::bridge::CF2ScanBridgeView;
use crate::scan::chunk_filter::CF2ScanDecodeView;
use crate::scan::verdict::CF2ScanVerdictView;
use crate::scan::zones::CSiftColPrune;
use crate::sink::image::{CPullImageView, CSiftStrCell};
use crate::source::totals::CAggAcc;
use crate::two::star_read::CTwoStarReadView;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::leaf_bridge::{
    F2AggLeafArgs, call_b, pg_bms_is_member, pg_chunk_cx, pg_mcxt_alloc, pg_mcxt_alloc_huge,
};

use crate::consts::SEC_ZONES;
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;

#[inline]
pub(crate) unsafe fn sift_f2e_pg_bms_is_member(x: c_int, bms: *const c_void) -> bool {
    unsafe { pg_bms_is_member(x, bms) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_alloc_huge_in_cx(
    cx: *mut HostMemCtx,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { pg_mcxt_alloc_huge(cx, bytes, err) }
}

#[inline]
pub(crate) unsafe fn sift_f2e_pg_totals_merge_cells(
    group: *mut c_void,
    accs: *const CAggAcc,
    stats: *mut c_void,
    nrows: u32,
    do_merge: bool,
    err: *mut SiftErrBuf,
) {
    if do_merge {
        let mut a =
            leaf::preaggregate_pg::AggGroupMergeCells::new(group.cast(), accs.cast_mut().cast());
        if unsafe { a.call(err) } != SiftStatus::Ok {
            return;
        }
    }
    if !stats.is_null() {
        // SAFETY: `stats` is a valid `CSiftAggScanStats`.
        unsafe { (*stats.cast::<CSiftAggScanStats>()).rows += u64::from(nrows) };
    }
}

// ---- preagg_dist / scan_bridge / preagg_time / two_star / sink_ext_image ----

pub(crate) unsafe fn sift_f2e_pg_part_read_zones_cached(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    err: *mut SiftErrBuf,
) -> *const SiftZone {
    let _pv = unsafe { leaf::primitives_pg::LeafAPhaseVisit::new(68).query() };

    let mut oa = leaf::preaggregate_pg::Rel1064::new(4, o.cast_mut().cast());
    unsafe { oa.call(err) };
    let rel = oa.arg0;
    let part = oa.arg1;

    let mut sa = leaf::preaggregate_pg::PartSection::new(SEC_ZONES as u32, part.cast());
    if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
        return ptr::null();
    }
    let zs = sa.arg0;
    // `SiftSecDirEntry.len` is at offset 16 (u16 tag, u16 flags, u32 pad, u64 off, u64 len).
    let zs_len = unsafe { *(zs.byte_add(16).cast::<u64>()) };

    let mut za = leaf::preaggregate_pg::Unconstify {
        oid0: 4,
        index1: phys,
        arg0: o.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { za.call(err) };
    let ncols = za.oid0;
    let ng = za.oid1;
    if phys < 0
        || (phys as u32) >= ncols
        || zs_len != u64::from(ncols) * u64::from(ng) * (size_of::<SiftZone>() as u64)
    {
        return ptr::null();
    }
    if !za.arg2.is_null() {
        return za.arg2.cast();
    }
    let cx = unsafe { pg_chunk_cx(za.arg0) };
    if za.arg1.is_null() {
        let arr = unsafe {
            pg_mcxt_alloc(
                cx,
                (ncols as usize) * size_of::<*mut c_void>(),
                0,
                true,
                err,
            )
        };
        if arr.is_null() {
            return ptr::null();
        }
        let mut set = leaf::preaggregate_pg::Unconstify {
            oid0: 4,
            flag0: true,
            arg0: o.cast_mut().cast(),
            arg1: arr.cast(),
            ..Default::default()
        };
        unsafe { set.call(err) };
    }
    let bytes = (ng as usize) * size_of::<SiftZone>();
    let z = unsafe { pg_mcxt_alloc(cx, bytes, 0, false, err) };
    if z.is_null() {
        return ptr::null();
    }
    let mut rd = leaf::preaggregate_pg::PartReadSectionBytes::new(
        rel.cast(),
        part.cast(),
        zs.cast(),
        z.cast(),
        (phys as u64) * u64::from(ng) * (size_of::<SiftZone>() as u64),
        bytes as u64,
    );
    if unsafe { rd.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let mut set = leaf::preaggregate_pg::Unconstify {
        oid0: 4,
        index1: phys,
        flag1: true,
        arg0: o.cast_mut().cast(),
        arg1: z.cast(),
        ..Default::default()
    };
    unsafe { set.call(err) };
    z.cast()
}

pub(crate) unsafe fn sift_f2e_pg_star_push_exact_exceeds_point(dim: *const c_void) -> bool {
    let a = unsafe { leaf::preaggregate_pg::StarPush::new(dim.cast_mut()).query() };
    a.flag0
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_bridge_view(s: *const c_void, out: &mut CF2ScanBridgeView) {
    let a = unsafe { leaf::preaggregate_pg::Opaque::new(s.cast_mut()).query() };
    let leaf::preaggregate_pg::Opaque {
        arg0: p0,
        arg1: p1,
        arg2: p2,
        arg3: p3,
        arg4: p4,
        arg5: p5,
        arg6: p6,
        ..
    } = a;
    *out = CF2ScanBridgeView {
        bridge: p0,
        bridge_skipped: p1.cast(),
        bridge_parts_skipped: p2.cast(),
        tid_range: a.flag0,
        tid_lo: a.value0,
        tid_hi: a.value1,
        preloaded: p3,
        cx: p4.cast(),
        preds: p5.cast(),
        ext_preds: p6.cast(),
        n_ext_preds: a.index0,
    };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_verdict_view(
    scan: *const c_void,
    out: &mut CF2ScanVerdictView,
) {
    let a = unsafe { leaf::preaggregate_pg::Opaque::new(scan.cast_mut()).query() };
    *out = CF2ScanVerdictView {
        preds: a.arg5.cast(),
        psets: a.arg8.cast(),
        npreds: a.index2,
        nsink_leaves: a.index3,
        ext_recheck: a.flag1,
        rowwin: a.arg9.cast(),
    };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_decode_view(s: *const c_void, out: &mut CF2ScanDecodeView) {
    let a = unsafe { leaf::preaggregate_pg::Opaque1050::new(1, s.cast_mut()).query() };
    let o = &mut *out;
    o.preds = a.arg0.cast();
    o.npreds = a.index0;
    o.has_sink = a.flag0;
    o.nret = a.index1;
    o.ret_leaf = a.arg1.cast();
    o.sink_leaves = a.arg2.cast();
    o.nsink_leaves = a.index2;
    o.sink_dict = a.arg3.cast();
    o.bytes_decoded = a.arg4.cast();
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_set_bscores(s: *mut c_void, bscores: *mut f32) {
    let _a = unsafe { leaf::preaggregate_pg::Opaque10502::new(s, bscores.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_note_pruned_search(s: *mut c_void) {
    let _a = unsafe { leaf::preaggregate_pg::F2Grans::new(s).query() };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_note_bridge_probe(
    s: *mut c_void,
    bytes_comp: u64,
    kept: c_int,
    no_bridge: bool,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::F2Grans1050::new(kept, bytes_comp, no_bridge, s.cast()).query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_preds(
    scan: *mut c_void,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::Opaque10503::new(
            true,
            npreds,
            scan.cast(),
            preds.cast_mut().cast(),
            parts_skipped.cast(),
        )
        .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_recheck(scan: *mut c_void) {
    let _a = unsafe { leaf::preaggregate_pg::Opaque10504::new(true, scan.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_heap_decide(scan: *mut c_void) {
    let _a = unsafe { leaf::preaggregate_pg::Opaque10505::new(true, scan.cast()).query() };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_zones(
    scan: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::Opaque10506::new(true, nzones, scan.cast(), zones.cast_mut().cast())
            .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_scan_set_dyn_preds(
    scan: *mut c_void,
    preds: *const c_void,
    npreds: c_int,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::Opaque10507::new(true, npreds, scan.cast(), preds.cast_mut().cast())
            .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_f2scan_zones(
    s: *const c_void,
    zones_out: *mut *const CSiftColPrune,
    nzones_out: &mut c_int,
) {
    let a = unsafe { leaf::preaggregate_pg::Opaque::new(s.cast_mut()).query() };
    unsafe {
        *zones_out = a.arg7.cast();
        *nzones_out = a.index1;
    }
}

pub(crate) unsafe fn sift_f2e_pg_lg_nrows(lg: *const c_void) -> c_int {
    let a = unsafe { leaf::preaggregate_pg::SiftLazyGranule::new(lg.cast_mut()).query() };
    a.index1
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_bridge_load_tids(
    rel: *mut HostRel,
    cd_map: *const c_void,
    g: u32,
    lg: *mut c_void,
    v: *const c_void,
    dg: *const c_void,
    snap: *mut c_void,
    tids: *mut u64,
    dead: *mut u64,
    n_out: &mut c_int,
    bytes_out: &mut u64,
    any_dead_out: &mut bool,
    err: *mut SiftErrBuf,
) {
    *bytes_out = 0;
    *any_dead_out = false;
    let n = unsafe { sift_f2e_pg_lg_nrows(lg) };
    *n_out = n;
    let mut ld = F2AggLeafArgs::ws(13, 0).ptrs((rel, lg));
    ld.s[0] = 0; // SIFT_COL_TID_IDX
    ld.s[1] = 1;
    if unsafe { call_b(102, &mut ld, err) } != SiftStatus::Ok {
        return;
    }
    *bytes_out = ld.u[0];
    let mut td = leaf::preaggregate_pg::GranuleTids {
        oid1: g,
        index0: n,
        arg0: v.cast_mut().cast(),
        arg1: tids.cast(),
        arg2: cd_map.cast_mut().cast(),
        arg3: dg.cast_mut().cast(),
        arg4: snap.cast(),
        arg5: dead.cast(),
        ..Default::default()
    };
    if unsafe { td.call(err) } == SiftStatus::Ok {
        *any_dead_out = td.flag0;
    }
}

pub(crate) unsafe fn sift_f2e_pg_pbind_pred_class(pb: *const c_void) -> *const u8 {
    let a = unsafe { leaf::preaggregate_pg::PredClass::new(pb.cast_mut()).query() };
    a.arg0.cast()
}

pub(crate) unsafe fn sift_f2e_pg_eb_vqual_active(eb: *const c_void) -> *const c_void {
    let a = unsafe { leaf::preaggregate_pg::AlwaysTrue::new(eb.cast_mut()).query() };
    a.arg0
}

pub(crate) unsafe fn sift_f2e_pg_tz_date_trunc_eq(
    d0: i32,
    d1: i32,
    stride: i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::primitives_pg::CalendarUnitName::new(d0, d1, stride);
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

pub(crate) unsafe fn sift_f2e_pg_time_bound_of(
    clause: *const c_void,
    out: &mut CTimeBoundOut,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate_pg::AggTimeBoundOf::new(4, clause.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
        return false;
    }
    *out = CTimeBoundOut {
        vartype: a.oid0,
        attno: a.index0,
        exact: a.flag1,
        empty: a.flag2,
        has_lo: a.flag3,
        has_hi: a.flag4,
        lo: a.number0,
        hi: a.number1,
        may_raise: a.flag5,
        safe_allow_inf: a.value0 != 0,
        safe_lo: a.number2,
        safe_hi: a.number3,
    };
    true
}

pub(crate) unsafe fn sift_f2e_pg_partbind_quals_exc(
    pb: *const c_void,
    quals_out: *mut *const CSiftPreaggQual,
    nquals_out: &mut c_int,
    exc_out: *mut *const c_void,
    nexc_out: &mut c_int,
) {
    let a =
        unsafe { leaf::preaggregate_pg::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    unsafe {
        *quals_out = a.arg6.cast();
        *nquals_out = a.index0;
        *exc_out = a.arg9;
        *nexc_out = a.index1;
    }
}

pub(crate) unsafe fn sift_f2e_pg_two_star_read_view(ctx: *mut c_void, out: &mut CTwoStarReadView) {
    let a = unsafe { leaf::preaggregate_pg::StarIn::new(ctx).query() };
    *out = CTwoStarReadView {
        pred: a.arg0.cast(),
        npred: a.index0,
        pred_dim: a.arg1.cast(),
        dict: a.arg2.cast(),
    };
}

pub(crate) unsafe fn sift_f2e_pg_two_star_in_values(
    ctx: *mut c_void,
    k: c_int,
    src: *const SiftColValue,
    nsrc: c_int,
    n_out: &mut u16,
    err: *mut SiftErrBuf,
) -> *const i64 {
    *n_out = 0;
    let mut a = leaf::preaggregate_pg::StarIn::new(ctx.cast());
    unsafe { a.call(err) };
    let npred = a.index0;
    let gcx: *mut HostMemCtx = a.arg4.cast();
    let vmem = a.arg5;
    if a.arg3.is_null() {
        // TwoStarIn is 24 bytes (src: ptr, nsrc: i32, n: u16, vals: ptr) -> 32 bytes aligned safely.
        let arr = unsafe { pg_mcxt_alloc(gcx, (npred.max(1) as usize) * 32, 0, true, err) };
        if arr.is_null() {
            return ptr::null();
        }
        let mut s = leaf::preaggregate_pg::StarIn1063::new(ctx.cast(), arr.cast());
        unsafe { s.call(err) };
    }
    let mut cur = leaf::preaggregate_pg::StarIn10632::new(3, 2, k, ctx.cast());
    unsafe { cur.call(err) };
    if cur.arg0 == src.cast_mut().cast() && cur.index0 == nsrc {
        *n_out = cur.oid0 as u16;
        return cur.arg1.cast();
    }
    let bytes = (nsrc as usize) * size_of::<i64>();
    let mut we = leaf::primitives_pg::MemWouldExceed::new(vmem.cast(), bytes as u64);
    unsafe { we.call(err) };
    if we.flag0 {
        return ptr::null();
    }
    let mut al = leaf::primitives_pg::MemAlloc::new(vmem.cast(), bytes as u64);
    if unsafe { al.call(err) } != SiftStatus::Ok || al.arg0.is_null() {
        return ptr::null();
    }
    let v: *mut i64 = al.arg0.cast();
    for i in 0..nsrc as usize {
        unsafe { *v.add(i) = (*src.add(i)).v.i };
    }
    let mut su = leaf::preaggregate_pg::I64SortUnique::new(nsrc as u32, v.cast());
    unsafe { su.call(err) };
    let uniq_n = su.value0 as u16;
    let mut wr = leaf::preaggregate_pg::StarIn10633::new(
        u32::from(uniq_n),
        k,
        nsrc,
        ctx.cast(),
        src.cast_mut().cast(),
        v.cast(),
    );
    unsafe { wr.call(err) };
    *n_out = uniq_n;
    v
}

pub(crate) unsafe fn sift_f2e_pg_pull_image_view(
    p: *mut c_void,
    g: c_int,
    out: &mut CPullImageView,
) {
    let a = unsafe { leaf::preaggregate_pg::Poison::new(2, g, p.cast()).query() };
    *out = CPullImageView {
        n: a.oid0,
        leaf: a.index0,
        image_kind: a.oid1,
        poison: a.arg0.cast(),
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2e_pg_pull_image_finish(
    p: *mut c_void,
    g: c_int,
    n: u32,
    total: u32,
    doc_valid: *mut u64,
    blocks: *mut u32,
    lengths: *mut u32,
    offsets: *mut u32,
    data: *mut c_void,
    valid: *mut u64,
    child_type: u32,
) {
    let _a = unsafe {
        leaf::preaggregate_pg::Grp {
            oid1: n,
            oid2: total,
            oid3: child_type,
            index1: g,
            arg0: p.cast(),
            arg1: doc_valid.cast(),
            arg2: blocks.cast(),
            arg3: lengths.cast(),
            arg4: offsets.cast(),
            arg5: data.cast(),
            arg6: valid.cast(),
        }
        .query()
    };
}

pub(crate) unsafe fn sift_f2e_pg_pull_read_and_patch_images(
    p: *mut c_void,
    leaf: c_int,
    img: *mut CSiftStrCell,
    tag: *mut u8,
    err: *mut SiftErrBuf,
) {
    let mut iv = leaf::preaggregate_pg::Poison {
        oid0: 2,
        arg0: p.cast(),
        ..Default::default()
    };
    unsafe { iv.call(err) };
    let gv = iv.arg1;
    let gm = iv.arg2;
    let mut rd = leaf::preaggregate_pg::GranuleStrs::new(leaf, gv.cast(), img.cast(), tag.cast());
    if unsafe { rd.call(err) } != SiftStatus::Ok || gm.is_null() {
        return;
    }
    let mut it: CSiftColDeltaPatchIter = unsafe { core::mem::zeroed() };
    let mut init =
        leaf::preaggregate_pg::ColDeltaPatchesOf::new(leaf + 1, (&raw mut it).cast(), gm.cast());
    unsafe { init.call(err) };
    loop {
        let mut nx = leaf::preaggregate_pg::ColDeltaPatchNext::new((&raw mut it).cast());
        unsafe { nx.call(err) };
        if nx.arg0.is_null() {
            break;
        }
        let pt = unsafe { &*nx.arg0.cast::<CSiftColDeltaPatch>() };
        let ord = usize::from(pt.row_ordinal);
        let isnull = (pt.flags & SIFT_CDCOL_IS_NULL) != 0;
        let vlen = u32::from(pt.vlen);
        unsafe {
            *tag.add(ord) = if (pt.flags & SIFT_CDCOL_HAS_TAG) != 0 {
                pt.tag
            } else {
                0
            };
            let copied = if isnull {
                ptr::null()
            } else {
                let dst = pg_mcxt_alloc(ptr::null_mut(), (vlen as usize).max(1), 0, false, err);
                if dst.is_null() {
                    return;
                }
                if vlen > 0 {
                    ptr::copy_nonoverlapping(
                        pt.val_bits as usize as *const u8,
                        dst.cast::<u8>(),
                        vlen as usize,
                    );
                }
                dst.cast::<c_char>()
            };
            *img.add(ord) = CSiftStrCell {
                p: copied,
                len: vlen,
                isnull,
            };
        }
    }
}
