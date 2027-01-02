use super::*;
pub(in crate::cube) fn sift_rs_f2a_scope_meta_ensure_topk(m: &SiftScopeMetaC) -> Result<bool, SiftError> {
    if !m.topk_packed.get() {
        return Ok(true);
    }
    let ok = unsafe {
        if topk_blocks(m.topk.get()).is_some() {
            sift_rs_f2a_scope_topk_open_blocks(m, false)?
        } else {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(m.topk_cx.get());
            topk_unpack(m)?
        }
    };
    m.topk_packed.set(!ok);
    Ok(ok)
}
fn section_find<'a>(body: Section<'a>, dir: &[SiftScopeSecEntryC], tag: u16) -> Result<Option<Section<'a>>, SiftError> {
    let Some(d) = dir.iter().find(|d| d.tag == tag) else {
        return Ok(None);
    };
    body.range(d.off, d.len).map(Some)
}
fn dayindex_valid(sec: Section<'_>, nnodes: u32, lazy: bool) -> Result<bool, SiftError> {
    use sift_f2_cube::l1_dayindex::{L1_DAYINDEX_HDR_LEN, decode_l1_dayindex_hdr, l1_dayindex_byte_len};
    if sec.len() < L1_DAYINDEX_HDR_LEN as u64 {
        return Ok(false);
    }
    if lazy {
        return Ok(true);
    }
    Ok(decode_l1_dayindex_hdr(&sec.read::<[u8; L1_DAYINDEX_HDR_LEN]>(0)?)
        .is_ok_and(|h| h.nnodes == nnodes && sec.len() == l1_dayindex_byte_len(h.nnodes)))
}
fn read_dims_meta(m: &mut SiftScopeMetaC, sec: Section<'_>) -> Result<bool, SiftError> {
    let hdr_sz = size_of::<SiftScopeDimsMetaHdrC>() as u64;
    if sec.len() < hdr_sz {
        return Ok(false);
    }
    let h: SiftScopeDimsMetaHdrC = sec.read(0)?;
    let (ndims, nrollups) = (usize::from(h.ndims), usize::from(h.nrollups));
    if ndims > SIFT_SCOPE_DIMS_CAP || nrollups > SIFT_SCOPE_ROLLUPS_CAP {
        return Ok(false);
    }
    let (dims, rollups) = (&mut m.dim_desc[..ndims], &mut m.rollup_def[..nrollups]);
    let rollups_off = hdr_sz + size_of_val(dims) as u64;
    if rollups_off + size_of_val(rollups) as u64 > sec.len() {
        return Ok(false);
    }
    sec.read_slice(hdr_sz, dims)?;
    sec.read_slice(rollups_off, rollups)?;
    m.ndims_meta = h.ndims;
    m.nrollups_meta = h.nrollups as u8;
    Ok(true)
}
pub unsafe fn sift_rs_f2a_scope_meta_open_range(
    m: *mut SiftScopeMetaC,
    obj: Section<'_>,
    flags: u32,
) -> Result<bool, SiftError> {
    unsafe {
        *m = sift_pg_base::zero::FromZeros::new_zeroed();
        open_range(&mut *m, obj, (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0)
    }
}
fn open_range(mr: &mut SiftScopeMetaC, obj: Section<'_>, lazy_topk: bool) -> Result<bool, SiftError> {
    let lazy = lazy_topk && obj.memory().is_none();
    let Some(tr) = obj.read_tail::<SiftScopeTrailerC>()? else {
        return Ok(false);
    };
    let dir_end = obj.len() - size_of::<SiftScopeTrailerC>() as u64;
    let nsec = tr.nsec as usize;
    if tr.magic != SIFT_SMETA_META_MAGIC
        || nsec > SIFT_SCOPE_SECTIONS_CAP
        || dir_end.checked_sub(tr.dir_off) != Some((nsec * size_of::<SiftScopeSecEntryC>()) as u64)
    {
        return Ok(false);
    }
    let mut dir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
    obj.read_slice(tr.dir_off, &mut dir[..nsec])?;
    let dir = &dir[..nsec];
    let body = obj.range(0, tr.dir_off)?;
    let hdr_sz = size_of::<SiftScopeMetaHeaderC>() as u64;
    let Some(hdr_sec) = section_find(body, dir, SEC_SCOPE_HDR)?.filter(|s| s.len() >= hdr_sz) else {
        return Ok(false);
    };
    mr.hdr = hdr_sec.read(0)?;
    let hflags = mr.hdr.flags;
    let is_v3 = MetaView::new(mr).is_native_v3();
    let partmap = hdr_sec.range(hdr_sz, hdr_sec.len() - hdr_sz)?;
    let nparts_mapped = if is_v3 { 0 } else { u64::from(mr.hdr.nparts) };
    let ring_flags = SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA;
    if mr.hdr.magic != SIFT_SMETA_META_MAGIC
        || (!is_v3 && mr.hdr.version != SIFT_SCOPE_META_VER)
        || partmap.len() != nparts_mapped * size_of::<SiftScopePartMapEntryC>() as u64
        || ((hflags & SIFT_SMETA_TOPK_WIDE) != 0) != (mr.hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS))
        || (hflags & ring_flags) != ring_flags
    {
        return Ok(false);
    }
    let Some(nrings) = rings_valid(&mr.hdr) else {
        return Ok(false);
    };
    mr.ntopk_rings = nrings;
    if !filter_valid(&mr.hdr) || u32::from(mr.hdr.topk) > SIFT_SCOPE_TOPK_CAP as u32 || mr.hdr.reserved_tail != 0 {
        return Ok(false);
    }
    unsafe {
        if (hflags & SIFT_SMETA_MAP_MEAS) != 0 {
            let Some(maps) = section_find(body, dir, SEC_SCOPE_MAP_MEAS)? else {
                return Ok(false);
            };
            scope_map_meas_read(&mut mr.map_meas, &maps.view(0, maps.len())?)?;
        }
        if let Some(bins) = section_find(body, dir, SEC_SCOPE_BASE_BINS)? {
            let bins = bins.view(0, bins.len())?;
            scope_base_bins_read(&mut *mr.base_bins.as_mut_ptr().cast(), &mut mr.map_meas, &bins)?;
            mr.has_base_bins = true;
        }
        if (hflags & SIFT_SMETA_LIST_MEAS) != 0 {
            let Some(lists) = section_find(body, dir, SEC_SCOPE_LIST_MEAS)? else {
                return Ok(false);
            };
            let lists = lists.view(0, lists.len())?;
            let (dst, base_bins) = (mr.list_meas.as_mut_ptr().cast(), mr.base_bins.as_ptr().cast());
            if !scope_list_meas_read(&mut *dst, &mut mr.map_meas, &*base_bins, &lists) {
                return Ok(false);
            }
        }
        mr.len = obj.len();
        mr.partmap.set(partmap);
        mr.parts = table_at(partmap, 0);
        let find = |tag, dst: &SiftScopeSectionC| -> Result<bool, SiftError> {
            Ok(section_find(body, dir, tag)?.inspect(|s| dst.set(*s)).is_some())
        };
        for (tag, dst) in [
            (SEC_SCOPE_L0_SLICE, &mr.l0),
            (SEC_SCOPE_L1, &mr.l1),
            (SEC_SCOPE_TOPK, &mr.topk),
            (SEC_SCOPE_MONTHMAP, &mr.monthmap),
            (SEC_SCOPE_L2, &mr.l2),
            (SEC_SCOPE_KEYDIR, &mr.keydir),
            (SEC_SCOPE_DICT, &mr.dict),
        ] {
            if !find(tag, dst)? {
                return Ok(false);
            }
        }
        type Check = unsafe fn(Section<'_>) -> Result<bool, SiftError>;
        let clustered = (hflags & SIFT_SMETA_CLUSTERED_PP) != 0;
        let checked: [(u16, &SiftScopeSectionC, bool, u64, Check); 4] = [
            (SEC_SCOPE_ENT_ROUTE, &mr.ent_route, clustered, SIFT_ENT_ROUTE_HDR_SIZE, sift_rs_f2a_ent_route_check),
            (SEC_SCOPE_MEMBER_KEYS, &mr.member_keys, true, SIFT_ENT_ROUTE_HDR_SIZE, sift_rs_f2a_ent_route_check),
            (SEC_SCOPE_PAIR_CKPT_V2, &mr.pair_ckpt_v2, true, SIFT_PAIR_CKPT_V2_HDR_SIZE, sift_rs_f2a_pck2_check),
            (SEC_SCOPE_MEMBER_POSTINGS, &mr.member_postings, true, SIFT_MEMBER_POST_HDR_SIZE, sift_rs_f2a_mpost_check),
        ];
        for (tag, dst, allowed, min_len, check) in checked {
            if find(tag, dst)? && !(allowed && if lazy { dst.len() >= min_len } else { check(dst.get())? }) {
                return Ok(false);
            }
        }
        for (tag, dst) in [
            (SEC_SCOPE_DAYBLOCKS, &mr.dayblocks),
            (SEC_SCOPE_L2_YEAR, &mr.l2_year),
            (SEC_SCOPE_EXCL, &mr.excl),
            (SEC_SCOPE_ENTITY_MONTH, &mr.entity_month),
            (SEC_SCOPE_DSET_STREAMS, &mr.dset_streams),
            (SEC_SCOPE_LAZY_GROUPS, &mr.lazy_groups),
            (SEC_SCOPE_OPT_DIR, &mr.opt_dir),
            (SEC_SCOPE_ABSORBED, &mr.absorbed),
            (SEC_SCOPE_LIST_CUBE, &mr.list_cube),
            (SEC_SCOPE_MEMBER_LIST_CUBE, &mr.member_list_cube),
        ] {
            find(tag, dst)?;
        }
        if find(crate::f2::consts::SEC_SCOPE_L1_DAYINDEX, &mr.l1_dayindex)?
            && !dayindex_valid(mr.l1_dayindex.get(), mr.hdr.nl1_nodes, lazy)?
        {
            return Ok(false);
        }
        if is_v3 {
            find(SEC_SCOPE_PART_CUBES, &mr.part_cubes)?;
            find(SEC_SCOPE_KEY_PART_ROUTE, &mr.key_part_route)?;
            if !find(SEC_SCOPE_PART_DIR, &mr.part_dir)? || !sift_rs_f2a_v3_meta_open(mr, lazy)? {
                return Ok(false);
            }
        } else {
            if find(SEC_SCOPE_PART_OWNER, &mr.part_owner)? && mr.part_owner.len() != u64::from(mr.hdr.nparts) * 8 {
                return Ok(false);
            }
            find(SEC_SCOPE_PART_CONTRIB, &mr.part_contrib)?;
        }
        if find(SEC_SCOPE_DIMS_META, &mr.dims_meta)?
            && let Some(dims) = section_find(body, dir, SEC_SCOPE_DIMS_META)?
            && !read_dims_meta(mr, dims)?
        {
            return Ok(false);
        }
        let (l0, l1, l2) = (mr.l0.get(), mr.l1.get(), mr.l2.get());
        let (l0_hi, l1_hi) = ((hflags & SIFT_SMETA_L0_OFF64) != 0, (hflags & SIFT_SMETA_L1_OFF64) != 0);
        let slice_sz = size_of::<SiftScopeL0SliceEntryC>() as u64;
        let node_sz = size_of::<SiftScopeL1NodeC>() as u64;
        let root_sz = size_of::<SiftScopeL2RootC>() as u64;
        let Some((o0, h0)) = footer_open(l0, mr.hdr.nl0_slices, slice_sz, lazy, l0_hi)? else {
            return Ok(false);
        };
        let Some((o1, h1)) = footer_open(l1, mr.hdr.nl1_nodes, node_sz, lazy, l1_hi)? else {
            return Ok(false);
        };
        let Some((o2, _)) = footer_open(l2, mr.hdr.nkeys, root_sz, lazy, false)? else {
            return Ok(false);
        };
        let tables = (table_at(l0, o0), table_at(l1, o1), table_at(l2, o2));
        (mr.slices, mr.nodes, mr.roots) = tables;
        (mr.slices_off, mr.l0_off64) = (o0, h0);
        (mr.nodes_off, mr.l1_off64) = (o1, h1);
        mr.roots_off = o2;
        if mr.keydir.len() != u64::from(mr.hdr.nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK)) * 8 {
            return Ok(false);
        }
        let mut topk_flags = 0u32;
        for d in dir {
            if d.tag == SEC_SCOPE_TOPK {
                topk_flags = u32::from(d.flags);
            } else if d.flags != 0 {
                return Ok(false);
            }
        }
        match topk_flags {
            SIFT_SEC_TOPK_BLOCKS | SIFT_SEC_TOPK_BLOCKS64 => {
                mr.topk_packed.set(lazy_topk);
                sift_rs_f2a_scope_topk_open_blocks(mr, topk_flags == SIFT_SEC_TOPK_BLOCKS64)
            }
            SIFT_SEC_LZ4 if lazy_topk => {
                mr.topk_stored.set(mr.topk.len());
                mr.topk_cx.set(sift_host_current_mcxt());
                mr.topk_packed.set(true);
                Ok(true)
            }
            SIFT_SEC_LZ4 => topk_unpack(mr),
            0 => {
                mr.topk_stored.set(mr.topk.len());
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
fn l2_find_ordinal(m: &SiftScopeMetaC, scope_key: i64) -> Result<Option<u32>, SiftError> {
    let keydir = m.keydir.get();
    let lo = crate::cube::common::lower_bound_u32((keydir.len() / 8) as u32, |mid| {
        Ok(keydir.read_nth::<i64>(0, mid)? <= scope_key)
    })?;
    let Some(block) = lo.checked_sub(1) else {
        return Ok(None);
    };
    let start = block * SIFT_SCOPE_KEY_BLOCK;
    let end = m.hdr.nkeys.min(start + SIFT_SCOPE_KEY_BLOCK);
    let found = sift_host::sort::try_binary_search_u64(u64::from(start), u64::from(end), |mid| {
        Ok(root_at(m, mid as u32)?.scope_key.cmp(&scope_key))
    })?;
    Ok(found.ok().map(|ord| ord as u32))
}
/// The root of `scope_key` and its ordinal.
pub fn sift_rs_f2a_scope_l2_find_ord(
    m: &SiftScopeMetaC,
    scope_key: i64,
) -> Result<Option<(u32, SiftScopeL2RootC)>, SiftError> {
    l2_find_ordinal(m, scope_key)?.map(|ord| Ok((ord, root_at(m, ord)?))).transpose()
}
/// The ordinal of `r` in `m`, or `u32::MAX` when `m` does not hold its key.
pub fn sift_rs_f2a_scope_root_ordinal(m: &SiftScopeMetaC, r: &SiftScopeL2RootC) -> Result<u32, SiftError> {
    Ok(l2_find_ordinal(m, r.scope_key)?.unwrap_or(u32::MAX))
}
