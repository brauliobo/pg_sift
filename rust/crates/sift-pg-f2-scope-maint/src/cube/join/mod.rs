use crate::cube::common::pg_bytes;
use crate::cube::object::node_at;
use crate::f2::cube::abi::{
    SIFT_L1_ALL_PURE, SIFT_L1_CELL_REL, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_BLOOM, SIFT_L1_HAS_IMPURE,
    SIFT_L1_MONTHS_FROM_DAYS, SIFT_L1_REL_OFF, SIFT_L2_HAS_MONTHMAP, SIFT_L2_HAS_MONTHS, SIFT_L2_HAS_NULL_TIME,
    SIFT_L2_NULL_TIME_KNOWN, SIFT_L2_PART_LOCAL, SIFT_L2_REL_OFF, SIFT_L2_SINGLE_L1, SIFT_SCOPE_INLINE_SCAN,
    SIFT_SCOPE_L1_CAP, SIFT_SCOPE_TOPK_CAP, SIFT_SCOPE_TOPK_RINGS_CAP, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_L1_MEAS_ONLY,
    SIFT_SMETA_PART_ALIGNED, SIFT_SMETA_TOPK_WIDE, SiftJoinSrcC, SiftKeyNodeRecC, SiftKeyRecC, SiftMonthMapAccC,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeMonthBucketC, SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeNewestC,
    SiftScopeShapeC, SiftScopeYearTableC, SiftTopKHeapC, sift_f2a_phase_visit_join, sift_f2a_spec_join_full_info,
    sift_f2a_src_map_gidx,
};
use crate::f2::cube::cube::{
    scube_init_inner, sift_rs_f2a_scube_merge, sift_rs_f2a_smonth_merge, sift_rs_f2a_smonth_merge_cube,
    sift_scube_free, sift_smonth_free,
};
use crate::f2::cube::cubewire::sift_rs_f2a_scube_read_ext;
use crate::f2::cube::dayblock::{
    sift_rs_f2a_l1_excl_read, sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days, sift_rs_f2a_syear_from_months,
    sift_sday_free,
};
use crate::f2::cube::emit::{
    shift_u32_checked, sift_block_end, sift_rs_f2a_l2_block_ex, sift_rs_f2a_put_refs, sift_scope_months_cover,
};
use crate::f2::cube::emit_stream::{
    SiftEmitStreamState, sift_emit_stream_opt, sift_key_rec_free, sift_rs_f2a_emit_stream_key_begin,
    sift_rs_f2a_emit_stream_key_finish, sift_rs_f2a_emit_stream_l1_node,
};
use crate::f2::cube::heap::{sift_topk_offer_excl, sift_topk_release};
use crate::f2::cube::join_coal::{
    sift_join_bloom_pair_candidate, sift_join_coalescible_pair, sift_join_coalescible_state,
    sift_rs_f2a_join_bloom_nodes_fit, sift_rs_f2a_join_bloom_union_fits, sift_rs_f2a_join_coal_fold_members,
    sift_rs_f2a_join_merge_l2_sources,
};
use crate::f2::cube::object::{sift_rs_f2a_scope_l1_base, sift_rs_f2a_scope_node_refs, sift_rs_f2a_scope_root_ordinal};
use crate::f2::cube::object_excl::sift_rs_f2a_scope_ring_excl_mask_ord;
use crate::f2::cube::part_contrib::sift_rs_f2a_scope_node_part_id;
use crate::f2::cube::topk::{
    sift_mmap_free, sift_rings_excl_masks, sift_rs_f2a_mmap_add, sift_rs_f2a_mmap_write, sift_rs_f2a_rings_write,
    sift_rs_f2a_scope_monthmap_bucket_granules, sift_rs_f2a_scope_monthmap_buckets,
    sift_rs_f2a_scope_monthmap_ngranules, sift_rs_f2a_scope_monthmap_nmonths, sift_rs_f2a_scope_topk_get_ring,
    sift_scope_ring_partial, sift_scope_ring_present,
};
use crate::f2::cube::{palloc, pfree};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::pg::PgBytes;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes;
use sift_pg_f2_storage::host::record_bytes_mut;
pub(crate) mod monthmap;
pub(crate) mod stream;
pub(crate) use stream::sift_rs_f2a_join_key_stream;
const NO_ORD: u32 = u32::MAX;
use crate::f2::cube::common::{SIFT_COAL_MEM_BLOOM, SIFT_COAL_MEM_EXACT, SIFT_COAL_MEM_RANGE};
#[inline]
const fn need_all() -> SiftScopeNeedMaskC {
    crate::f2::cube::delta::need_all_mask()
}
#[inline]
pub(crate) const fn meas_only_shape(s: SiftScopeShapeC) -> SiftScopeShapeC {
    SiftScopeShapeC {
        nmeas: s.nmeas,
        ndims: 0,
        float_meas: s.float_meas,
        bin_meas: s.bin_meas,
        nrollups: 0,
        ndsets: 0,
        minmax: s.minmax,
        dim_bins: false,
        rollup: [crate::f2::cube::abi::SiftScopeRollupDefC { nd: 0, dim: [0; 6] };
            crate::f2::cube::abi::SIFT_SCOPE_ROLLUPS_CAP],
    }
}
use crate::f2::cube::build::scope_independent_slices as independent_slices;
use crate::f2::cube::dayblock_emit::ext_top2_key_min;
#[inline]
pub(crate) const fn block_fits(base: u32, blk_len: u32, off: u32, len: u32) -> bool {
    off >= base && (off - base) <= blk_len && len <= blk_len - (off - base)
}
#[inline]
fn newest_cmp(a: &SiftScopeNewestC, b: &SiftScopeNewestC) -> core::cmp::Ordering {
    a.time.cmp(&b.time).then_with(|| a.gidx.cmp(&b.gidx)).then_with(|| a.row_ord.cmp(&b.row_ord))
}
#[inline]
fn src_needs_ref_rewrite(s: &SiftJoinSrcC, nd: &SiftScopeL1NodeC, remap: bool) -> bool {
    s.gidx_shift != 0
        || !s.part_gidx_map.is_null()
        || ((s.slice_base != 0 || remap) && (nd.flags & SIFT_L1_HAS_IMPURE) != 0)
}
fn decode_refs_buf(bytes: &[u8], nrefs: u32, out: &mut [SiftScopeGranRefC]) -> Result<(), sift_host::SiftError> {
    crate::f2::cube::decode_gran_refs(bytes, nrefs, out, "scope join: a damaged ref list")
}
fn finish_node_refs(nr: &mut SiftKeyNodeRecC, mut blk: PgBytes<'_>, old_len: u32) -> Result<(), sift_host::SiftError> {
    let block_len = blk.len() as u32;
    let shift = i64::from(block_len) - i64::from(nr.block_len);
    let base = if (nr.node.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { nr.node.ref_off };
    let cbase = if (nr.node.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 { 0 } else { base };
    nr.node.ref_len = block_len - (nr.block_len - old_len);
    let shift_rel = |off: u32, rel_base: u32, what: &str| shift_u32_checked(off - rel_base, shift, what);
    if nr.node.bloom_len > 0 {
        nr.node.bloom_off = (shift_rel(nr.node.bloom_off, base, "scope level-1 bloom"))?;
    }
    nr.node.all_cube_off = (shift_rel(nr.node.all_cube_off, base, "scope level-1 cube"))?;
    if nr.node.nmonths > 0 {
        nr.node.month_dir_off = (shift_rel(nr.node.month_dir_off, base, "scope level-1 month directory"))?;
        let mut cells = vec![SiftScopeMonthCellC::default(); usize::from(nr.node.nmonths)];
        let len = size_of_val(cells.as_slice());
        let stored = blk.as_mut_slice().get_mut(nr.node.month_dir_off as usize..).and_then(|dir| dir.get_mut(..len));
        let stored = stored.ok_or_else(|| {
            crate::err_of(SiftStatus::ErrCorruptOtherData, "scope join: a month directory outside its block")
        })?;
        record_bytes_mut(&mut cells).copy_from_slice(stored);
        for cell in &mut cells {
            cell.cube_off = shift_rel(cell.cube_off, cbase, "scope level-1 month cube")?;
        }
        stored.copy_from_slice(record_bytes(&cells));
    }
    if nr.node.day_len > 0 {
        nr.node.day_off = (shift_rel(nr.node.day_off, base, "scope level-1 days"))?;
    }
    if nr.node.excl_len > 0 {
        nr.node.excl_off = (shift_rel(nr.node.excl_off, base, "scope level-1 excl"))?;
    }
    nr.node.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
    nr.block = blk.into_raw().data;
    nr.block_len = block_len;
    Ok(())
}
unsafe fn rewrite_node_refs_buf(
    nr: &mut SiftKeyNodeRecC,
    src_blk: *const c_char,
    src_len: u32,
    refs: &[SiftScopeGranRefC],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let old_len = nr.node.ref_len;
        let mut blk = encode_refs_si(refs, u32::from(nr.node.nrefs))?;
        let tail_len = (src_len - old_len) as usize;
        if tail_len > 0 {
            let tail = sift_pg_base::guard::opt_slice(src_blk.add(old_len as usize).cast::<u8>(), tail_len);
            blk.append(tail)?;
        }
        finish_node_refs(nr, blk, old_len)
    }
}
#[inline]
unsafe fn encode_refs_si<'a>(refs: &[SiftScopeGranRefC], nrefs: u32) -> Result<PgBytes<'a>, sift_host::SiftError> {
    unsafe {
        let mut blk = pg_bytes(1024)?;
        sift_rs_f2a_put_refs(&mut blk, refs.as_ptr(), nrefs)?;
        Ok(blk)
    }
}
pub unsafe fn sift_rs_f2a_join_node_refs(
    nr: &mut SiftKeyNodeRecC,
    remap: &RefMapper<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrr = &mut *nr;
        let old_len = nrr.node.ref_len;
        let nrefs = nrr.node.nrefs as usize;
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1)];
        if !nrr.block.is_null() {
            decode_refs_buf(
                sift_pg_base::guard::opt_slice(nrr.block.cast(), old_len as usize),
                u32::from(nrr.node.nrefs),
                &mut refs,
            )?;
        } else {
            let mut _got = 0u32;
            sift_rs_f2a_scope_node_refs(&*nrr.from.cast::<SiftScopeMetaC>(), &nrr.node, refs.as_mut_ptr(), &mut _got)?;
        }
        for rf in refs.iter_mut().take(nrefs) {
            *rf = remap(*rf)?;
        }
        let mut blk = encode_refs_si(&refs, u32::from(nrr.node.nrefs))?;
        let tail_len = (nrr.block_len - old_len) as usize;
        if tail_len > 0 {
            if !nrr.block.is_null() {
                blk.append(sift_pg_base::guard::opt_slice(nrr.block.add(old_len as usize).cast(), tail_len))?;
            } else {
                let mut tail = vec![0u8; tail_len];
                let from = nrr.block_off + u64::from(old_len);
                (*nrr.from.cast::<SiftScopeMetaC>()).l1.get().read_slice(from, &mut tail)?;
                blk.append(&tail)?;
            }
        }
        finish_node_refs(nrr, blk, old_len)
    }
}
pub(crate) unsafe fn sift_rs_f2a_join_rec_copy_stream(
    st: &mut SiftEmitStreamState,
    m: &SiftScopeMetaC,
    ord: u32,
    root: &SiftScopeL2RootC,
    remap: Option<&RefMapper<'_>>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mr, rr) = (m, &*root);
        if mr.topk_packed.get() {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope join: the rings of the summary were not unpacked",
            ));
        }
        let l2_base = if (rr.flags & SIFT_L2_REL_OFF) != 0 { 0 } else { rr.all_cube_off };
        let l2_end = if rr.nmonths > 0 {
            u64::from(rr.month_dir_off) + u64::from(rr.nmonths) * (size_of::<SiftScopeMonthCellC>() as u64)
        } else {
            u64::from(l2_base) + u64::from(rr.all_cube_len)
        };
        if l2_end < u64::from(l2_base) || l2_end - u64::from(l2_base) > u64::from(u32::MAX) {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-2 block length overflows"));
        }
        sift_rs_f2a_emit_stream_key_begin(&mut *st)?;
        for i in 0..rr.l1_count {
            sift_pg_base::pg::check_interrupts()?;
            let nd = node_at(m, rr.l1_first + i)?;
            let old_base = if (nd.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { nd.ref_off };
            let bend = sift_block_end(&nd);
            if bend < u64::from(old_base) || bend - u64::from(old_base) > u64::from(u32::MAX) {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-1 block length overflows"));
            }
            let blk_off = sift_rs_f2a_scope_l1_base(m, &nd)?;
            let mut nr = SiftKeyNodeRecC {
                node: nd,
                block: ptr::null(),
                block_len: (bend - u64::from(old_base)) as u32,
                pad0: 0,
                block_off: blk_off,
                from: ptr::from_ref(m).cast(),
                from_ord: 0,
                pad1: 0,
            };
            if let Some(remap) = remap.filter(|_| (nr.node.flags & SIFT_L1_HAS_IMPURE) != 0) {
                sift_rs_f2a_join_node_refs(&mut nr, remap)?;
            }
            let res = sift_rs_f2a_emit_stream_l1_node(st, &nr, crate::cube::abi::Section::EMPTY);
            pfree(nr.block.cast_mut());
            res?;
        }
        let mut rec: SiftKeyRecC = FromZeros::new_zeroed();
        let rec = {
            let p = &mut rec;
            p.root = *rr;
            p.from_ord = ord;
            p.from = m;
            p.topk_wide = (mr.hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
            p.l2block_len = (l2_end - u64::from(l2_base)) as u32;
            p.l2block_off = rr.all_cube_off;
            &mut rec
        };
        sift_rs_f2a_emit_stream_key_finish(&mut *st, rec)
    }
}
/* ---- Multi-source streaming key join ---- */
#[derive(Copy, Clone)]
struct NodeSrc {
    meta: *const SiftScopeMetaC,
    nd: SiftScopeL1NodeC,
    origin: u32,
    idx: u32,
    part_id: u64,
}
struct NodeLoaded {
    blk: *const c_char,
    blk_len: u32,
    buf: Vec<u8>,
    refs: [SiftScopeGranRefC; SIFT_SCOPE_L1_CAP],
    nrefs: u32,
    refs_decoded: bool,
    valid: bool,
}
impl NodeLoaded {
    fn new() -> Self {
        Self {
            blk: ptr::null(),
            blk_len: 0,
            buf: Vec::new(),
            refs: [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP],
            nrefs: 0,
            refs_decoded: false,
            valid: false,
        }
    }
}
pub(crate) type RefMapper<'a> = dyn Fn(SiftScopeGranRefC) -> Result<SiftScopeGranRefC, sift_host::SiftError> + 'a;
unsafe fn ensure_refs(
    nl: &mut NodeLoaded,
    ns: &NodeSrc,
    s: &SiftJoinSrcC,
    remap: Option<&RefMapper<'_>>,
) -> Result<(), sift_host::SiftError> {
    if nl.refs_decoded {
        return Ok(());
    }
    if ns.nd.ref_len > nl.blk_len {
        return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-1 ref range outside block"));
    }
    decode_refs_buf(
        unsafe { sift_pg_base::guard::opt_slice(nl.blk.cast(), ns.nd.ref_len as usize) },
        u32::from(ns.nd.nrefs),
        &mut nl.refs,
    )?;
    nl.nrefs = u32::from(ns.nd.nrefs);
    for q in 0..(nl.nrefs as usize) {
        let mut rf = nl.refs[q];
        rf.global_granule_idx = unsafe {
            sift_f2a_src_map_gidx(
                sift_pg_base::guard::opt_slice(s.part_gidx_map.cast(), s.npart_gidx_map as usize),
                s.gidx_shift,
                rf.global_granule_idx,
            )
        };
        if rf.slice_id < SIFT_SCOPE_INLINE_SCAN {
            rf.slice_id += s.slice_base;
        }
        if let Some(map) = remap {
            rf = map(rf)?;
        }
        nl.refs[q] = rf;
    }
    nl.refs_decoded = true;
    Ok(())
}
unsafe fn load_node(
    nl: &mut NodeLoaded,
    ns: &NodeSrc,
    s: &SiftJoinSrcC,
    need_refs: bool,
    remap: Option<&RefMapper<'_>>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let patched = if !s.patched_nodes.is_null() {
            let p = &sift_pg_base::guard::opt_slice(s.patched_nodes, ((&*s.root).l1_count) as usize)[ns.idx as usize];
            if !p.block.is_null() { Some(p) } else { None }
        } else {
            None
        };
        if let Some(p) = patched {
            nl.blk = p.block;
            nl.blk_len = p.block_len;
        } else {
            let nd = &ns.nd;
            let old_base = if (nd.flags & SIFT_L1_REL_OFF) != 0 { 0 } else { nd.ref_off };
            let blk_off = sift_rs_f2a_scope_l1_base(&*ns.meta, nd)?;
            let bend = sift_block_end(&*nd);
            if bend < u64::from(old_base) || bend - u64::from(old_base) > u64::from(u32::MAX) {
                return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-1 block length overflows"));
            }
            let blen = (bend - u64::from(old_base)) as u32;
            let l1_sec = (*ns.meta).l1.get();
            if let Some(bytes) = l1_sec.memory() {
                if !l1_sec.fits(blk_off, u64::from(blen)) {
                    return Err(crate::err_of(SiftStatus::ErrInvariant, "scope join: level-1 block outside section"));
                }
                nl.blk = bytes[blk_off as usize..].as_ptr().cast();
            } else {
                if (blen as usize) > nl.buf.len() {
                    nl.buf.resize((blen as usize).max(4096), 0);
                }
                if blen > 0 {
                    l1_sec.read_slice(blk_off, &mut nl.buf[..blen as usize])?;
                }
                nl.blk = nl.buf.as_ptr().cast::<c_char>();
            }
            nl.blk_len = blen;
        }
        nl.refs_decoded = false;
        nl.valid = true;
        if need_refs {
            return ensure_refs(nl, ns, s, remap);
        }
        Ok(())
    }
}
