use crate::consts::SEC_ZONES;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::time::{CSiftPreaggQual, CTimeBoundOut};
use crate::scan::bridge::CF2ScanBridgeView;
use crate::scan::chunk_filter::CF2ScanDecodeView;
use crate::scan::verdict::CF2ScanVerdictView;
use crate::scan::zones::CSiftColPrune;
use crate::sink::image::{CPullImageView, CSiftStrCell};
use crate::source::totals::CAggAcc;
use crate::two::star_read::CTwoStarReadView;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF2Scan, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggScanStats;
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaPatchIter;
use sift_pg_f2_storage::manifest::col_delta_types::CSiftColDeltaPatch;
use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftColValue, SiftZone};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    pg_bms_is_member, pg_chunk_cx, pg_mcxt_alloc, pg_mcxt_alloc_huge,
};
#[inline]
pub(crate) unsafe fn sift_f2e_pg_bms_is_member(
    x: c_int,
    bms: *const sift_abi::PgBitmapset,
) -> bool {
    unsafe { pg_bms_is_member(x, bms) }
}
#[inline]
#[allow(dead_code)]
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
    stats: *mut CSiftAggScanStats,
    nrows: u32,
    do_merge: bool,
    err: *mut SiftErrBuf,
) {
    if do_merge {
        let mut a =
            leaf::preaggregate::AggGroupMergeCells::new(group.cast(), accs.cast_mut().cast());
        if unsafe { a.call(err) } != SiftStatus::Ok {
            return;
        }
    }
    if !stats.is_null() {
        unsafe { (*stats).rows += u64::from(nrows) };
    }
}
pub(crate) unsafe fn sift_f2e_pg_part_read_zones_cached(
    o: *const CSiftF2GranOffer,
    phys: c_int,
    err: *mut SiftErrBuf,
) -> *const SiftZone {
    let _pv = unsafe { leaf::primitives::LeafAPhaseVisit::new(68).query() };
    let mut oa = leaf::preaggregate::Rel1064::new(4, o.cast_mut().cast());
    unsafe { oa.call(err) };
    let rel = oa.arg0;
    let part = oa.arg1;
    let mut sa = leaf::preaggregate::PartSection::new(SEC_ZONES as u32, part.cast());
    if unsafe { sa.call(err) } != SiftStatus::Ok || sa.arg0.is_null() {
        return ptr::null();
    }
    let zs = sa.arg0;
    let zs_len = unsafe { *(zs.byte_add(16).cast::<u64>()) };
    let mut za = sift_pg_base::req!(leaf::preaggregate::Unconstify; oid0: 4, index1: phys, arg0: o.cast_mut().cast());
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
        let mut set = sift_pg_base::req!(leaf::preaggregate::Unconstify; oid0: 4, flag0: true, arg0: o.cast_mut().cast(), arg1: arr);
        unsafe { set.call(err) };
    }
    let bytes = (ng as usize) * size_of::<SiftZone>();
    let z = unsafe { pg_mcxt_alloc(cx, bytes, 0, false, err) };
    if z.is_null() {
        return ptr::null();
    }
    let mut rd = leaf::preaggregate::PartReadSectionBytes::new(
        rel.cast(),
        part,
        zs.cast(),
        z,
        (phys as u64) * u64::from(ng) * (size_of::<SiftZone>() as u64),
        bytes as u64,
    );
    if unsafe { rd.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    let mut set = sift_pg_base::req!(leaf::preaggregate::Unconstify; oid0: 4, index1: phys, flag1: true, arg0: o.cast_mut().cast(), arg1: z);
    unsafe { set.call(err) };
    z.cast()
}
pub(crate) unsafe fn sift_f2e_pg_star_push_exact_exceeds_point(dim: *const c_void) -> bool {
    let a = unsafe { leaf::preaggregate::StarPush::new(dim.cast_mut().cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_bridge_view(
    s: *const HostF2Scan,
    out: &mut CF2ScanBridgeView,
) {
    let a = unsafe { leaf::preaggregate::Opaque::new(s.cast_mut().cast()).query() };
    let leaf::preaggregate::Opaque {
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
        preloaded: p3.cast(),
        cx: p4.cast(),
        preds: p5.cast(),
        ext_preds: p6.cast(),
        n_ext_preds: a.index0,
    };
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_verdict_view(
    scan: *const HostF2Scan,
    out: &mut CF2ScanVerdictView,
) {
    let a = unsafe { leaf::preaggregate::Opaque::new(scan.cast_mut().cast()).query() };
    *out = CF2ScanVerdictView {
        preds: a.arg5.cast(),
        psets: a.arg8.cast(),
        npreds: a.index2,
        nsink_leaves: a.index3,
        ext_recheck: a.flag1,
        rowwin: a.arg9.cast(),
    };
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_decode_view(
    s: *const HostF2Scan,
    out: &mut CF2ScanDecodeView,
) {
    let a = unsafe { leaf::preaggregate::Opaque1050::new(1, s.cast_mut().cast()).query() };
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
pub(crate) unsafe fn sift_f2e_pg_f2scan_set_bscores(s: *mut HostF2Scan, bscores: *mut f32) {
    let _a = unsafe { leaf::preaggregate::Opaque10502::new(s.cast(), bscores.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_note_pruned_search(s: *mut HostF2Scan) {
    let _a = unsafe { leaf::preaggregate::F2Grans::new(s.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_note_bridge_probe(
    s: *mut HostF2Scan,
    bytes_comp: u64,
    kept: c_int,
    no_bridge: bool,
) {
    let _a = unsafe {
        leaf::preaggregate::F2Grans1050::new(kept, bytes_comp, no_bridge, s.cast()).query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_preds(
    scan: *mut sift_abi::HostIndexScan,
    preds: *const SiftColPred,
    npreds: c_int,
    parts_skipped: *mut u64,
) {
    let _a = unsafe {
        leaf::preaggregate::Opaque10503::new(
            true,
            npreds,
            scan.cast(),
            preds.cast_mut().cast(),
            parts_skipped.cast(),
        )
        .query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_scan_set_ext_recheck(scan: *mut sift_abi::HostIndexScan) {
    let _a = unsafe { leaf::preaggregate::Opaque10504::new(true, scan.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_scan_set_heap_decide(scan: *mut sift_abi::HostIndexScan) {
    let _a = unsafe { leaf::preaggregate::Opaque10505::new(true, scan.cast()).query() };
}
pub(crate) unsafe fn sift_f2e_pg_scan_set_zones(
    scan: *mut sift_abi::HostIndexScan,
    zones: *const CSiftColPrune,
    nzones: c_int,
) {
    let _a = unsafe {
        leaf::preaggregate::Opaque10506::new(true, nzones, scan.cast(), zones.cast_mut().cast())
            .query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_scan_set_dyn_preds(
    scan: *mut sift_abi::HostIndexScan,
    preds: *const c_void,
    npreds: c_int,
) {
    let _a = unsafe {
        leaf::preaggregate::Opaque10507::new(true, npreds, scan.cast(), preds.cast_mut().cast())
            .query()
    };
}
pub(crate) unsafe fn sift_f2e_pg_f2scan_zones(
    s: *const HostF2Scan,
    zones_out: &mut *const CSiftColPrune,
    nzones_out: &mut c_int,
) {
    let a = unsafe { leaf::preaggregate::Opaque::new(s.cast_mut().cast()).query() };
    *zones_out = a.arg7.cast();
    *nzones_out = a.index1;
}
pub(crate) unsafe fn sift_f2e_pg_lg_nrows(lg: *const c_void) -> c_int {
    let a = unsafe { leaf::preaggregate::SiftLazyGranule::new(lg.cast_mut().cast()).query() };
    a.index1
}
pub(crate) struct SiftF2ePgBridgeLoadTidsArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) cd_map: *const c_void,
    pub(crate) g: u32,
    pub(crate) lg: *mut c_void,
    pub(crate) v: *const c_void,
    pub(crate) dg: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) tids: *mut u64,
    pub(crate) dead: *mut u64,
    pub(crate) n_out: &'a0 mut c_int,
    pub(crate) bytes_out: &'a1 mut u64,
    pub(crate) any_dead_out: &'a2 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2e_pg_bridge_load_tids(
    SiftF2ePgBridgeLoadTidsArgs {
        rel,
        cd_map,
        g,
        lg,
        v,
        dg,
        snap,
        tids,
        dead,
        n_out,
        bytes_out,
        any_dead_out,
        err,
    }: SiftF2ePgBridgeLoadTidsArgs<'_, '_, '_>,
) {
    *bytes_out = 0;
    *any_dead_out = false;
    let n = unsafe { sift_f2e_pg_lg_nrows(lg) };
    *n_out = n;
    let mut ld = sift_pg_base::req!(leaf::preaggregate::LazyGranuleLoad; index0: 0, arg0: (rel).cast(), arg1: (lg).cast(), index1: 1);
    if unsafe { ld.call(err) } != SiftStatus::Ok {
        return;
    }
    *bytes_out = ld.value0;
    let mut td = sift_pg_base::req!(leaf::preaggregate::GranuleTids; oid1: g, index0: n, arg0: v.cast_mut().cast(), arg1: tids.cast(), arg2: cd_map.cast_mut().cast(), arg3: dg.cast_mut().cast(), arg4: snap.cast(), arg5: dead.cast());
    if unsafe { td.call(err) } == SiftStatus::Ok {
        *any_dead_out = td.flag0;
    }
}
pub(crate) unsafe fn sift_f2e_pg_pbind_pred_class(pb: *const c_void) -> *const u8 {
    let a = unsafe { leaf::preaggregate::PredClass::new(pb.cast_mut()).query() };
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2e_pg_eb_vqual_active(eb: *const c_void) -> *const c_void {
    let a = unsafe { leaf::preaggregate::AlwaysTrue::new(eb.cast_mut()).query() };
    a.arg0
}
pub(crate) unsafe fn sift_f2e_pg_tz_date_trunc_eq(
    d0: i32,
    d1: i32,
    stride: i64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::primitives::CalendarUnitName::new(d0, d1, stride);
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2e_pg_time_bound_of(
    clause: *const sift_abi::PgNode,
    out: &mut CTimeBoundOut,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggTimeBoundOf::new(4, clause.cast_mut().cast());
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
    quals_out: &mut *const CSiftPreaggQual,
    nquals_out: &mut c_int,
    exc_out: &mut *const c_void,
    nexc_out: &mut c_int,
) {
    let a = unsafe { leaf::preaggregate::KeyDim::new(1, ptr::null_mut(), pb.cast_mut()).query() };
    *quals_out = a.arg6.cast();
    *nquals_out = a.index0;
    *exc_out = a.arg9.cast();
    *nexc_out = a.index1;
}
pub(crate) unsafe fn sift_f2e_pg_two_star_read_view(ctx: *mut c_void, out: &mut CTwoStarReadView) {
    let a = unsafe { leaf::preaggregate::StarIn::new(ctx).query() };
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
    let mut a = leaf::preaggregate::StarIn::new(ctx);
    unsafe { a.call(err) };
    let npred = a.index0;
    let gcx: *mut HostMemCtx = a.arg4.cast();
    let vmem = a.arg5;
    if a.arg3.is_null() {
        let arr = unsafe { pg_mcxt_alloc(gcx, (npred.max(1) as usize) * 32, 0, true, err) };
        if arr.is_null() {
            return ptr::null();
        }
        let mut s = leaf::preaggregate::StarIn1063::new(ctx.cast(), arr.cast());
        unsafe { s.call(err) };
    }
    let mut cur = leaf::preaggregate::StarIn10632::new(3, 2, k, ctx.cast());
    unsafe { cur.call(err) };
    if cur.arg0 == src.cast_mut().cast() && cur.index0 == nsrc {
        *n_out = cur.oid0 as u16;
        return cur.arg1.cast();
    }
    let bytes = (nsrc as usize) * size_of::<i64>();
    let mut we = leaf::primitives::MemWouldExceed::new(vmem.cast(), bytes as u64);
    unsafe { we.call(err) };
    if we.flag0 {
        return ptr::null();
    }
    let mut al = leaf::primitives::MemAlloc::new(vmem.cast(), bytes as u64);
    if unsafe { al.call(err) } != SiftStatus::Ok || al.arg0.is_null() {
        return ptr::null();
    }
    let v: *mut i64 = al.arg0.cast();
    for i in 0..nsrc as usize {
        unsafe { *v.add(i) = (*src.add(i)).v.i };
    }
    let mut su = leaf::preaggregate::I64SortUnique::new(nsrc as u32, v.cast());
    unsafe { su.call(err) };
    let uniq_n = su.value0 as u16;
    let mut wr = leaf::preaggregate::StarIn10633::new(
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
    let a = unsafe { leaf::preaggregate::Poison::new(2, g, p).query() };
    *out = CPullImageView {
        n: a.oid0,
        leaf: a.index0,
        image_kind: a.oid1,
        poison: a.arg0.cast(),
    };
}
pub(crate) struct SiftF2ePgPullImageFinishArgs {
    pub(crate) p: *mut c_void,
    pub(crate) g: c_int,
    pub(crate) n: u32,
    pub(crate) total: u32,
    pub(crate) doc_valid: *mut u64,
    pub(crate) blocks: *mut u32,
    pub(crate) lengths: *mut u32,
    pub(crate) offsets: *mut u32,
    pub(crate) data: *mut u8,
    pub(crate) valid: *mut u64,
    pub(crate) child_type: u32,
}
pub(crate) unsafe fn sift_f2e_pg_pull_image_finish(
    SiftF2ePgPullImageFinishArgs {
        p,
        g,
        n,
        total,
        doc_valid,
        blocks,
        lengths,
        offsets,
        data,
        valid,
        child_type,
    }: SiftF2ePgPullImageFinishArgs,
) {
    let _a = unsafe {
        leaf::preaggregate::Grp {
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
    let mut iv = sift_pg_base::req!(leaf::preaggregate::Poison; oid0: 2, arg0: p);
    unsafe { iv.call(err) };
    let gv = iv.arg1;
    let gm = iv.arg2;
    let mut rd = leaf::preaggregate::GranuleStrs::new(leaf, gv, img.cast(), tag.cast());
    if unsafe { rd.call(err) } != SiftStatus::Ok || gm.is_null() {
        return;
    }
    let mut it: CSiftColDeltaPatchIter = unsafe { core::mem::zeroed() };
    let mut init = leaf::preaggregate::ColDeltaPatchesOf::new(leaf + 1, (&raw mut it).cast(), gm);
    unsafe { init.call(err) };
    loop {
        let mut nx = leaf::preaggregate::ColDeltaPatchNext::new((&raw mut it).cast());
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
