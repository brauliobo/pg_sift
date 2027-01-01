use crate::common::CScopeDecl;
use crate::leaf::cd_exec::*;
use sift_pg_base::zero::FromZeros;
use sift_table_f2::col_delta::page::PointTailKey;
pub unsafe fn cds_map_key_now_try(
    rel: &sift_abi::HostRel,
    v: &CSiftTblVis,
    e: &CSiftPartitionEntry,
    pin: &CSiftF2PartPin,
    tv_ref: Option<&CSiftPartTailView>,
) -> Result<Option<CScanMapKey>, SiftError> {
    unsafe {
        let sio = crate::leaf::snap_details(&*v.snap, true);
        let snap_ty = sio.snap_type as c_int;
        let (curcid, xmin, xmax) = (sio.cid, sio.xmin, sio.xmax);
        let latest = snap_ty == SNAPSHOT_ANY;
        let snap_xcc = sio.xact_compl;
        if !latest && (snap_ty != SNAPSHOT_MVCC || snap_xcc == 0) {
            return Ok(None);
        }
        let (mut loc, mut rfl) = (CRelFileLocator::default(), 0u8);
        sift_f2_pg_rel_info(rel.as_ptr(), &mut loc, ptr::null_mut(), ptr::null_mut(), &mut rfl);
        let rec = (rfl & (1 << 1)) != 0;
        let env = crate::leaf::cd_env_io()?;
        let mut k = CScanMapKey::default();
        k.part_id = e.part_id;
        k.part_gen = pin.part_gen;
        k.recovery = rec;
        k.manifest_gen = e.manifest_gen;
        k.manifest_blk = e.manifest_blk;
        k.tail_blk = partentry_disk_tail_blk(e);
        k.snap_xcc = if latest { env.u1 } else { snap_xcc };
        k.snap_xmin = xmin;
        k.snap_xmax = xmax;
        k.curcid = curcid;
        k.subxid = env.b;
        if !rec {
            k.appends = sift_part_appends(&loc, e.part_id as u32);
            if !latest && tv_ref.is_none() {
                return Ok(Some(k));
            }
        }
        let a: CSiftColDeltaAnchor = if let Some(tv) = tv_ref {
            core::ptr::read_unaligned(ptr::from_ref(&tv.col_delta).cast())
        } else {
            let raw = sift_manifest_read_col_delta(rel, ptr::from_ref(e).cast());
            core::ptr::read(ptr::from_ref(&raw).cast())
        };
        k.anchor_magic = a.magic;
        k.anchor_ver = a.version;
        k.anchor_npages = a.npages;
        k.anchor_head = a.delta_head_blkno;
        k.anchor_flags = a.flags;
        k.anchor_min_xid = a.min_xid;
        k.anchor_max_xid = a.max_xid;
        if rec && tv_ref.is_none_or(|tv| tv.cd_entries.is_null()) {
            if !cd_anchor_has_chain(&a) {
                return Ok(None);
            }
            let (mut buf, mut pg) = (0i32, ptr::null_mut());
            sift_f2_pg_blk_read_try(rel.as_ptr(), a.delta_head_blkno, BUFFER_LOCK_SHARE, &mut buf, &mut pg)?;
            let tp = if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 { SIFT_PT_COL_DELTA_DIR } else { SIFT_PT_COL_DELTA };
            let exp = crate::leaf::cd_page_expect_snap(rel, &*pg.cast(), a.delta_head_blkno, tp, e.part_id as u32, 0);
            if exp.is_ok()
                && let Some(s) =
                    sift_rs_decode_head_page_stamp(sift_pg_base::guard::opt_slice(pg.cast(), sift_abi::SIFT_RS_BLCKSZ))
            {
                (k.head_gen, k.head_lsn, k.head_used, k.head_crc) = (s.gen_id, s.lsn, s.used, s.crc);
            }
            sift_f2_pg_buf_unlock_release(buf);
            exp?;
        }
        Ok(Some(k))
    }
}
#[derive(Debug)]
pub struct CdsLoadMapReq<'a> {
    pub rel: &'a HostRel,
    pub cx: *mut sift_abi::HostMemCtx,
    pub vis: &'a mut CSiftTblVis,
    pub e: &'a CSiftPartitionEntry,
    pub tv: Option<&'a CSiftPartTailView>,
    pub ver: u64,
    pub pg: u64,
    pub ng: u32,
    pub g: u32,
    pub whole: bool,
    pub point: bool,
    pub bloom: u64,
}
#[derive(Debug)]
pub struct ScanMap {
    pub map: *mut crate::types::CSiftColDeltaPartMap,
    pub bytes: usize,
    pub settled: bool,
    pub from_cache: bool,
}
pub unsafe fn cds_load_map_try(
    CdsLoadMapReq { rel, cx, vis, e, tv, ver, pg, ng, g, whole, point, bloom }: CdsLoadMapReq<'_>,
) -> Result<ScanMap, SiftError> {
    unsafe {
        let mut loaded = ptr::null_mut();
        let mut settled = false;
        let hit = sift_col_delta_mapcache_get(MapcacheGetReq {
            r: rel.as_ptr().cast(),
            e: ptr::from_ref(e).cast(),
            vt: tv.map_or(ptr::null(), ptr::from_ref).cast(),
            ver,
            pg,
            ng,
            g: if whole { u32::MAX } else { g },
            sc: if point { g } else { u32::MAX },
            v: ptr::from_mut(vis).cast(),
            ab: bloom,
            m: &mut loaded,
            set: &mut settled,
        });
        if !hit {
            let pr = CSiftColDeltaPrune {
                part_gen: pg,
                by_granule: !whole,
                granule_lo: g,
                granule_hi: g,
                attnum_bloom: bloom,
            };
            let mcx = sift_col_delta_part_map_context(cx);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx);
            if let Some(result) = cdi_load_map_pruned_try(rel, e, tv, &pr, ng, vis, ver)? {
                loaded = result.map.cast();
                settled = result.settled;
            } else {
                loaded = ptr::null_mut();
            }
            drop(_old_mcxt);
            loaded = sift_col_delta_part_map_share(mcx, loaded.cast()).cast();
        }
        let bytes = loaded.cast::<crate::types::CSiftColDeltaPartMap>().as_ref().map_or(0, |m| m.bytes);
        Ok(ScanMap { map: loaded.cast(), bytes, settled, from_cache: hit })
    }
}
pub unsafe fn cds_view_tail<'a>(
    view: Option<&'a CSiftPlanSnapshot>,
    entry: &CSiftPartitionEntry,
) -> (Option<&'a CSiftPartTailView>, u64) {
    view.map_or((None, 0), |v| (unsafe { sift_col_delta_view_tail(v, entry) }, v.manifest_version))
}
unsafe extern "C" fn patch_decoded_rs(gb_p: *mut c_void, phys: c_int) {
    // SAFETY: caller guarantees `gb_p` points to a live `CSiftF2GranuleBuf` with valid column arrays.
    unsafe {
        let Some(view) = crate::views::TableScanView::from_raw(gb_p.cast()) else {
            return;
        };
        let gb = view.raw;
        let store = &*gb.store;
        let pin = &*gb.pin;
        let map = sift_pg_base::view::opt_ref(pin.col_map.cast::<crate::common::CSiftF2ColMap>());
        let leaf: c_int = match map {
            None => phys,
            Some(m) => {
                if phys < m.phys_ncols {
                    c_int::from(sift_pg_base::guard::opt_slice(m.leaf_of_phys, m.phys_ncols as usize)[phys as usize])
                } else {
                    -1
                }
            }
        };
        if leaf < 0 {
            return;
        }
        let lfu = leaf as usize;
        let store_kind = sift_pg_base::guard::opt_slice(store.kinds, lfu + 1)[lfu];
        if map.is_some_and(|m| c_int::from(sift_pg_base::guard::opt_slice(m.phys_kind, lfu + 1)[lfu]) != store_kind) {
            return;
        }
        let phu = phys as usize;
        let col_tags = sift_pg_base::guard::opt_slice_mut(gb.col_tag, phu + 1);
        let mut cells = CSiftColDeltaCells {
            kind: store_kind,
            i: view.col_i.get(phu).copied().unwrap_or(ptr::null_mut()),
            f: view.col_f.get(phu).copied().unwrap_or(ptr::null_mut()),
            s: view.col_s.get(phu).copied().unwrap_or(ptr::null_mut()),
            isnull: view.col_isnull.get(phu).copied().unwrap_or(ptr::null_mut()),
            tagp: &raw mut col_tags[phu],
            nrows: view.nrows as u32,
            cx: gb.cx,
        };
        let leaf_attno = sift_pg_base::guard::opt_slice(store.leaf_attno, lfu + 1)[lfu];
        sift_col_delta_apply_cells(ptr::from_mut(&mut cells).cast(), gb.patch_arg.cast(), leaf_attno);
    }
}
pub unsafe fn cds_attach_gb(
    gb: &mut CSiftF2GranuleBuf,
    pm: sift_pg_base::pg::borrow::PgRef<'_, crate::types::CSiftColDeltaPartMap>,
    gm: sift_pg_base::pg::borrow::PgRef<'_, crate::types::CSiftColDeltaGranMap>,
) {
    unsafe { sift_col_delta_part_map_hold_in(gb.cx, pm.as_ptr()) };
    gb.patch_arg = gm.as_ptr().cast();
    gb.patch = Some(patch_decoded_rs);
}
pub unsafe fn cds_point_read_try(
    rel: &HostRel,
    v: &CSiftTblVis,
    tail: &mut Option<CPointTailHolder>,
    mut now: CSiftPartitionEntry,
    pgen: u64,
    ver: u64,
) -> Result<Option<(StructReadGuard, CSiftPartitionEntry, CSiftPartTailView)>, SiftError> {
    unsafe {
        sift_f2_pg_gate(SIFT_F2_GATE_CD_FETCH);
        let guard = StructReadGuard::begin(rel)?;
        let snap_ty = crate::leaf::snap_type_of(&*v.snap);
        let (mut loc, mut rfl) = (CRelFileLocator::default(), 0u8);
        sift_f2_pg_rel_info(rel.as_ptr(), &mut loc, ptr::null_mut(), ptr::null_mut(), &mut rfl);
        let recovery = (rfl & (1 << 1)) != 0;
        let mut meta = SiftColMetaPageData::default();
        let cacheable = if !recovery && ver != 0 && snap_ty == SNAPSHOT_MVCC && !v.serializable {
            sift_pg_base::host_result!(sift_f2_pg_col_meta_read_try(rel.as_ptr(), &mut meta))?;
            meta.manifest_version == ver
        } else {
            false
        };
        let app = if cacheable { sift_part_appends(&loc, now.part_id as u32) } else { 0 };
        if let Some(tail) = tail.as_ref()
            && sift_rs_point_tail_cache_hit(
                cacheable,
                PointTailKey {
                    ver: tail.ver,
                    gen_id: tail.gen_id,
                    part_id: tail.part_id,
                    appends: tail.appends,
                    tail_blk: tail.view.tail_blk,
                },
                PointTailKey {
                    ver,
                    gen_id: now.manifest_gen,
                    part_id: now.part_id,
                    appends: app,
                    tail_blk: partentry_disk_tail_blk(&now),
                },
            )
        {
            return Ok(Some((guard, now, tail.view)));
        }
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        if !sift_part_tail_read_chain_at(guard.as_ref(), ptr::from_mut(&mut now).cast(), ver, pgen, &mut tv) {
            return Ok(None);
        }
        if cacheable {
            *tail =
                Some(CPointTailHolder { ver, gen_id: now.manifest_gen, part_id: now.part_id, appends: app, view: tv });
        }
        Ok(Some((guard, now, tv)))
    }
}
pub unsafe fn sift_col_delta_writers_of(
    rel: &sift_abi::HostRel,
    loc: &CSiftF2Loc,
    tid: u64,
    ops: &CSiftColDeltaOps,
) -> CSiftColDeltaWriters {
    unsafe {
        let mut w = CSiftColDeltaWriters::default();
        let mut e = loc.entry;
        let Some(gb) = sift_pg_base::view::opt_ref(loc.gb.cast::<CSiftF2GranuleBuf>()) else {
            return w;
        };
        let Some(pin) = sift_pg_base::view::opt_ref(gb.pin) else {
            return w;
        };
        if (e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 || pin.part_gen == 0 {
            return w;
        }
        let t = CSiftColDeltaTarget { part_gen: pin.part_gen, granule_id: gb.granule_id, row_ordinal: loc.row, tid };
        crate::common::tbl_pg_val(rel.as_ptr(), || {
            let guard = StructReadGuard::begin(rel)?;
            let mut rloc = CRelFileLocator::default();
            sift_f2_pg_rel_info(rel.as_ptr(), &mut rloc, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
            let app = sift_part_appends(&rloc, e.part_id as u32);
            let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
            if loc.captured_version != 0 {
                part_tail_read_captured_inner(
                    rel,
                    &*ptr::from_ref(&e).cast::<sift_f2_manifest::wire::SiftPartitionEntry>(),
                    loc.captured_version,
                    &mut *ptr::from_mut(&mut tv),
                )?;
            } else if !sift_part_tail_read_chain_at(
                guard.as_ref(),
                ptr::from_mut(&mut e).cast(),
                0,
                t.part_gen,
                ptr::from_mut(&mut tv),
            ) {
                tv.has_col_delta = false;
            }
            if tv.has_col_delta {
                let anchor = &*ptr::from_ref(&tv.col_delta).cast::<CSiftColDeltaAnchor>();
                if !col_delta_log_fits(&*rel, &e, anchor)? {
                    sift_f2_pg_gate(SIFT_F2_GATE_CD_WRITERS);
                    w = sift_col_delta_foreign_writers(rel, &e, anchor, &t, ops, app);
                } else {
                    with_delta_log(&*rel, &e, &tv, app, |lg| {
                        visit_col_delta(lg, t.tid, |h| cd_rec_is_of_row(h, &t) && cd_writers_add(&mut w, h, ops))
                    })?;
                }
            }
            Ok(w)
        })
    }
}
use crate::host::sift_f2s_kept;
pub unsafe fn sift_col_delta_protected_attrs<'a>(
    rel: &HostRel,
    s: &'a crate::types::CSiftF2Store,
) -> Result<sift_pg_base::pg::borrow::PgSet<'a>, SiftError> {
    unsafe {
        let mut atts: Vec<i16> = Vec::new();
        let has_connect = !s.opts.connect.is_null() && *s.opts.connect != 0;
        if has_connect {
            for l in 0..s.ncols.max(0) as usize {
                atts.push(*s.leaf_attno.add(l));
            }
        } else {
            for i in 0..s.nscopes.max(0) as usize {
                let d = &*s.scopes.cast::<CScopeDecl>().add(i);
                atts.push(*s.leaf_attno.add(d.member_leaf as usize));
                if d.time_leaf >= 0 {
                    atts.push(*s.leaf_attno.add(d.time_leaf as usize));
                }
                for l in 0..s.ncols.max(0) {
                    if sift_f2s_kept(s, d.spec, l) {
                        atts.push(*s.leaf_attno.add(l as usize));
                    }
                }
            }
        }
        for k in 0..s.nkey.max(0) as usize {
            atts.push(*s.leaf_attno.add(usize::from(s.key_cols[k])));
        }
        for l in 0..s.ncols.max(0) {
            let a = *s.leaf_attno.add(l as usize);
            if *s.att_first.add(a as usize) != l {
                atts.push(a);
            }
        }
        crate::leaf::cd_index_deltas(rel, s, &atts, !has_connect)
    }
}
pub unsafe fn sift_col_delta_latest_of(rel: &sift_abi::HostRel, loc: &CSiftF2Loc, tid: u64) -> CSiftColDeltaLast {
    unsafe { sift_col_delta_writers_of(rel, loc, tid, &col_delta_ops_init(None)).newest }
}
pub unsafe fn cd_modify_verdict(
    rel: &sift_abi::HostRel,
    loc: &CSiftF2Loc,
    tid: u64,
    cid: u32,
    snap: &sift_abi::HostSnap,
) -> CSiftColDeltaVerdict {
    let last = unsafe { sift_col_delta_latest_of(rel, loc, tid) };
    if !last.found {
        return CSiftColDeltaVerdict::default();
    }
    let mut rloc = CRelFileLocator::default();
    let mut vis: CSiftTblVis = FromZeros::new_zeroed();
    unsafe {
        crate::f2::mvcc::sift_rs_tbl_f2_vis_begin(&mut vis, rel, snap);
        let ops = col_delta_ops_init(Some(&mut vis));
        sift_f2_pg_rel_info(rel.as_ptr(), &mut rloc, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        sift_col_delta_judge(ptr::from_ref(&rloc).cast(), tid, cid, &last, ptr::from_ref(&ops).cast())
    }
}
