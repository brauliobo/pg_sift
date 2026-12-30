use crate::common::CScopeDecl;
use crate::leaf::cd_exec::*;
use sift_pg_base::zero::FromZeros;
use sift_table_f2::col_delta::page::PointTailKey;
pub unsafe fn cds_map_key_now_try(
    rel: *mut sift_abi::HostRel,
    vis_p: *mut u8,
    e_p: *const u8,
    pin_p: *const u8,
    tv_p: *const u8,
    k_p: *mut CScanMapKey,
    ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let v = &*vis_p.cast::<CSiftTblVis>();
        let mut snap_ty = 0i32;
        let (mut curcid, mut xmin, mut xmax) = (0u32, 0u32, 0u32);
        sift_f2_pg_snap_info(
            v.snap.cast(),
            &mut snap_ty,
            &mut curcid,
            &mut xmin,
            &mut xmax,
            ptr::null_mut(),
        );
        let latest = snap_ty == SNAPSHOT_ANY;
        let snap_xcc = { crate::leaf::cd_snap_meta(v.snap.cast())?.u0 };
        if !latest && (snap_ty != SNAPSHOT_MVCC || snap_xcc == 0) {
            *ok = false;
            return Ok(());
        }
        let e = &*e_p.cast::<CSiftPartitionEntry>();
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let (mut loc, mut rfl) = (CRelFileLocator::default(), 0u8);
        sift_f2_pg_rel_info(rel, &mut loc, ptr::null_mut(), ptr::null_mut(), &mut rfl);
        let rec = (rfl & (1 << 1)) != 0;
        let env = crate::leaf::cd_env_io()?;
        let k = &mut *k_p;
        *k = FromZeros::new_zeroed();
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
            if !latest && tv_p.is_null() {
                *ok = true;
                return Ok(());
            }
        }
        let tv_ref = sift_pg_base::view::opt_ref(tv_p.cast::<CSiftPartTailView>());
        let a: CSiftColDeltaAnchor = if let Some(tv) = tv_ref {
            core::ptr::read_unaligned(ptr::from_ref(&tv.col_delta).cast())
        } else {
            let raw = sift_manifest_read_col_delta(rel, e_p.cast());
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
                *ok = false;
                return Ok(());
            }
            let (mut buf, mut pg) = (0i32, ptr::null_mut());
            sift_f2_pg_blk_read_try(
                rel,
                a.delta_head_blkno,
                BUFFER_LOCK_SHARE,
                &mut buf,
                &mut pg,
            )?;
            let tp = if (a.flags & SIFT_CDLA_INDEXED_DIR) != 0 {
                SIFT_PT_COL_DELTA_DIR
            } else {
                SIFT_PT_COL_DELTA
            };
            let exp = crate::leaf::cd_page_expect_snap(
                rel,
                pg.cast(),
                a.delta_head_blkno,
                tp,
                e.part_id as u32,
                0,
            );
            if exp.is_ok() {
                sift_rs_decode_head_page_stamp(
                    pg.cast(),
                    &mut k.head_gen,
                    &mut k.head_lsn,
                    &mut k.head_used,
                    &mut k.head_crc,
                );
            }
            sift_f2_pg_buf_unlock_release(buf);
            exp?;
        }
        *ok = true;
        Ok(())
    }
}
#[derive(Debug)]
pub struct CdsLoadMapReq<'a0, 'a1, 'a2, 'a3> {
    pub rel: *mut sift_abi::HostRel,
    pub cx: *mut sift_abi::HostMemCtx,
    pub vis: *mut u8,
    pub e: *const u8,
    pub tv: *const u8,
    pub ver: u64,
    pub pg: u64,
    pub ng: u32,
    pub g: u32,
    pub whole: bool,
    pub point: bool,
    pub bloom: u64,
    pub mo: &'a0 mut *mut u8,
    pub mb: &'a1 mut usize,
    pub set: &'a2 mut bool,
    pub fc: &'a3 mut bool,
}
pub unsafe fn cds_load_map_try(
    CdsLoadMapReq {
        rel,
        cx,
        vis,
        e,
        tv,
        ver,
        pg,
        ng,
        g,
        whole,
        point,
        bloom,
        mo,
        mb,
        set,
        fc,
    }: CdsLoadMapReq<'_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut loaded = ptr::null_mut();
        let mut settled = false;
        let hit = sift_col_delta_mapcache_get(MapcacheGetReq {
            r: rel.cast(),
            e: e.cast(),
            vt: tv.cast(),
            ver,
            pg,
            ng,
            g: if whole { u32::MAX } else { g },
            sc: if point { g } else { u32::MAX },
            v: vis.cast(),
            ab: bloom,
            m: &mut loaded,
            set: &mut settled,
        });
        if hit {
            *fc = true;
        } else {
            let pr = CSiftColDeltaPrune {
                part_gen: pg,
                by_granule: !whole,
                granule_lo: g,
                granule_hi: g,
                attnum_bloom: bloom,
            };
            let mcx = sift_col_delta_part_map_context(cx);
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(mcx);
            loaded = (sift_col_delta_load_map_pruned(
                rel.cast(),
                e.cast(),
                tv.cast(),
                &pr,
                ng,
                vis.cast(),
                ver,
                &mut settled,
            ))
            .cast();
            drop(_old_mcxt);
            loaded = sift_col_delta_part_map_share(mcx, loaded.cast()).cast();
            *fc = false;
        }
        let bytes = if !loaded.is_null() {
            let mut n_g = 0u32;
            let mut nb = 0usize;
            crate::leaf::cd_maint::cd_pm_info(loaded.cast_const().cast(), &mut n_g, &mut nb);
            nb
        } else {
            0
        };
        *mo = loaded.cast();
        *mb = bytes;
        *set = settled;
        Ok(())
    }
}
pub unsafe fn cds_gran_changes(m: *mut u8, g: u32) -> *const u8 {
    unsafe { crate::leaf::cd_delta_changes(m.cast(), g).cast() }
}
pub unsafe fn cds_view_tail(v: *const u8, e: *const u8, ver: &mut u64) -> *const u8 {
    unsafe {
        *ver = sift_pg_base::view::opt_ref(v.cast::<CSiftPlanSnapshot>())
            .map_or(0, |snap| snap.manifest_version);
        sift_col_delta_view_tail(v.cast(), e.cast()).cast()
    }
}
pub unsafe fn cds_gb_pin_gran(gb_p: *const u8, pin: &mut *const u8, g: &mut u32) {
    // SAFETY: caller guarantees `gb_p` points to an initialized `CSiftF2GranuleBuf`.
    unsafe {
        if let Some(view) = crate::views::TableScanView::from_raw(gb_p.cast()) {
            *pin = view.raw.pin.cast();
            *g = view.granule_id;
        }
    }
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
                    c_int::from(
                        sift_pg_base::guard::opt_slice(m.leaf_of_phys, m.phys_ncols as usize)
                            [phys as usize],
                    )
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
        if map.is_some_and(|m| {
            c_int::from(sift_pg_base::guard::opt_slice(m.phys_kind, lfu + 1)[lfu]) != store_kind
        }) {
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
        sift_col_delta_apply_cells(
            ptr::from_mut(&mut cells).cast(),
            gb.patch_arg.cast(),
            leaf_attno,
        );
    }
}
pub unsafe fn cds_attach_gb_try(
    gb_p: *mut u8,
    pm: *mut u8,
    gm: *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let gb = &mut *gb_p.cast::<CSiftF2GranuleBuf>();
        sift_col_delta_part_map_hold_in(gb.cx, pm.cast());
        gb.patch_arg = gm.cast_mut().cast();
        gb.patch = (patch_decoded_rs as *mut u8).cast();
        Ok(())
    }
}
pub unsafe fn cds_point_read_try(
    rel: *mut sift_abi::HostRel,
    vis_p: *mut u8,
    tail_p: *mut u8,
    entry_p: *const u8,
    gb_p: *const u8,
    ver: u64,
    ds: *mut u8,
) -> Result<(*const u8, bool), sift_host::SiftError> {
    unsafe {
        let mut mo: *const u8 = ptr::null();
        let gb = &*gb_p.cast::<CSiftF2GranuleBuf>();
        let Some(pin) = sift_pg_base::view::opt_ref(gb.pin) else {
            return Ok((ptr::null(), true));
        };
        let pgen = pin.part_gen;
        if pgen == 0 {
            return Ok((ptr::null(), true));
        }
        sift_f2_pg_gate(SIFT_F2_GATE_CD_FETCH);
        let guard = StructReadGuard::begin(rel)?;
        let mut now = *entry_p.cast::<CSiftPartitionEntry>();
        let v = &*vis_p.cast::<CSiftTblVis>();
        let mut snap_ty = 0i32;
        sift_f2_pg_snap_info(
            v.snap.cast(),
            &mut snap_ty,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let (mut loc, mut rfl) = (CRelFileLocator::default(), 0u8);
        sift_f2_pg_rel_info(rel, &mut loc, ptr::null_mut(), ptr::null_mut(), &mut rfl);
        let recovery = (rfl & (1 << 1)) != 0;
        let mut meta = SiftColMetaPageData::default();
        let cacheable = if !recovery && ver != 0 && snap_ty == SNAPSHOT_MVCC && !v.serializable {
            sift_pg_base::host_result!(sift_f2_pg_col_meta_read_try(rel, &mut meta))?;
            meta.manifest_version == ver
        } else {
            false
        };
        let app = if cacheable {
            sift_part_appends(&loc, now.part_id as u32)
        } else {
            0
        };
        let tail = &mut *tail_p.cast::<CPointTailHolder>();
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        let c;
        if sift_rs_point_tail_cache_hit(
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
        ) {
            tv = tail.view;
            c = true;
        } else {
            c = sift_part_tail_read_chain_at(
                guard.as_ref(),
                ptr::from_mut(&mut now).cast(),
                ver,
                pgen,
                ptr::from_mut(&mut tv),
            );
            if c && cacheable {
                *tail = CPointTailHolder {
                    ver,
                    gen_id: now.manifest_gen,
                    part_id: now.part_id,
                    appends: app,
                    view: tv,
                };
            }
        }
        if c {
            sift_rs_col_delta_scan_granule_tv(
                ds.cast::<SiftColDeltaScanRs>(),
                ptr::from_ref(&now).cast(),
                gb.pin.cast(),
                gb.granule_id,
                ptr::from_ref(&tv).cast(),
                0,
                &mut *(&raw mut mo).cast(),
            )?;
        }
        Ok((mo, c))
    }
}
pub unsafe fn sift_col_delta_writers_of(
    rel: *mut sift_abi::HostRel,
    loc_p: *const CSiftF2Loc,
    tid: u64,
    ops: *const CSiftColDeltaOps,
) -> CSiftColDeltaWriters {
    unsafe {
        let (mut w, loc) = (CSiftColDeltaWriters::default(), &*loc_p);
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
        let t = CSiftColDeltaTarget {
            part_gen: pin.part_gen,
            granule_id: gb.granule_id,
            row_ordinal: loc.row,
            tid,
        };
        crate::common::tbl_pg_val(rel, || {
            let guard = StructReadGuard::begin(rel)?;
            let mut rloc = CRelFileLocator::default();
            sift_f2_pg_rel_info(
                rel,
                &mut rloc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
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
                let mut fits = false;
                sift_rs_col_delta_log_fits(
                    rel,
                    ptr::from_ref(&e).cast(),
                    ptr::from_ref(&tv.col_delta).cast(),
                    &mut fits,
                )?;
                if !fits {
                    sift_f2_pg_gate(SIFT_F2_GATE_CD_WRITERS);
                    w = sift_col_delta_foreign_writers(
                        rel,
                        ptr::from_ref(&e).cast(),
                        ptr::from_ref(&tv.col_delta).cast(),
                        &t,
                        ops,
                        app,
                    );
                } else {
                    let mut lg = ptr::null();
                    sift_rs_col_delta_log(
                        rel,
                        ptr::from_ref(&e).cast(),
                        ptr::from_ref(&tv).cast(),
                        app,
                        &mut lg,
                    )?;
                    let mut i = sift_col_delta_log_newest(lg, t.tid);
                    while i >= 0 {
                        let h = &*sift_col_delta_log_hdr(lg, i);
                        if cd_rec_is_of_row(h, &t) && cd_writers_add(&mut w, h, &*ops) {
                            break;
                        }
                        i = sift_col_delta_log_prev(lg, i);
                    }
                }
            }
            Ok(w)
        })
    }
}
use crate::host::sift_f2s_kept;
pub unsafe fn sift_col_delta_protected_attrs(
    rel: *mut sift_abi::HostRel,
    store_p: *const crate::types::CSiftF2Store,
) -> *mut u8 {
    unsafe {
        let s = &*store_p;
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
                    if sift_f2s_kept(store_p, d.spec, l) {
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
        crate::leaf::cd_index_deltas(
            rel,
            store_p.cast(),
            atts.as_ptr().cast(),
            atts.len() as u32,
            !has_connect,
        )
        .unwrap_or(ptr::null_mut())
        .cast()
    }
}
struct ChainOutRs {
    d: DiskChainRs,
    w: Option<CSiftColDeltaWriter>,
    anchor: *mut CSiftColDeltaAnchor,
    next: CFullTransactionId,
    carry: *mut u8,
}
pub unsafe fn cd_chain_out_alloc(
    r: *mut u8,
    e: *const u8,
    a: *mut CSiftColDeltaAnchor,
    _em: unsafe extern "C" fn(*mut c_void, *mut CSiftColDeltaBatch),
    cs: &mut *mut *mut c_void,
) -> *mut c_void {
    let boxed = Box::new(ChainOutRs {
        d: DiskChainRs::new(r.cast(), e.cast(), a),
        w: None,
        anchor: a,
        next: CFullTransactionId { value: 0 },
        carry: ptr::null_mut(),
    });
    let raw = Box::into_raw(boxed);
    unsafe {
        (*raw).w = Some(sift_col_delta_disk_writer(
            ptr::from_mut(&mut (*raw).d).cast(),
        ));
        *a = cd_anchor_none();
        *cs = ptr::from_mut(&mut (*raw).carry).cast();
    }
    raw.cast()
}
pub unsafe fn cd_chain_out_append_page(o_p: *mut u8, p: *mut CSiftColDeltaBatch) {
    unsafe {
        let o = &mut *o_p.cast::<ChainOutRs>();
        let Some(w) = o.w.as_ref() else {
            return;
        };
        sift_col_delta_chain_append(
            ptr::from_ref(w).cast(),
            o.anchor.cast(),
            p,
            o.next.value,
            u32::MAX,
        );
    }
}
pub unsafe fn cd_chain_out_prep_feed(o_p: *mut u8, np: c_int, next: CFullTransactionId) -> *mut u8 {
    unsafe {
        let o = &mut *o_p.cast::<ChainOutRs>();
        if np > 0 {
            o.d.gen_next = sift_manifest_new_gen(o.d.rel, np as u32);
            o.d.gen_left = np as u32;
        }
        o.next = next;
        o.carry
    }
}
pub unsafe fn cd_chain_out_take_carry(o_p: *mut u8) -> *mut u8 {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    let c = o.carry;
    o.carry = ptr::null_mut();
    c
}
pub unsafe fn cd_chain_out_disk_ptr(o_p: *mut u8) -> *mut u8 {
    let o = unsafe { &mut *o_p.cast::<ChainOutRs>() };
    ptr::from_mut(&mut o.d).cast()
}
pub unsafe fn cd_chain_out_drop(o_p: *mut u8) {
    unsafe { sift_pg_base::guard::drop_raw_box(o_p.cast::<ChainOutRs>()) };
}
pub unsafe fn cd_entry_zero(out: *mut u8) {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftPartitionEntry>())
            .fill(0)
    };
}
pub unsafe fn cd_latest_of_into(r: *mut u8, l: *const u8, t: u64, out: &mut CSiftColDeltaLast) {
    unsafe {
        let o = col_delta_ops_init(ptr::null_mut());
        *out = sift_col_delta_writers_of(r.cast(), l.cast(), t, &o).newest;
    }
}
pub unsafe fn cd_modify_verdict_into(
    r: *mut u8,
    _l: *const u8,
    t: u64,
    c: u32,
    s: *mut u8,
    last: *const CSiftColDeltaLast,
    out_p: *mut u8,
) {
    unsafe {
        let out = &mut *out_p.cast::<CSiftColDeltaVerdict>();
        if !((*last).found) {
            *out = CSiftColDeltaVerdict::default();
            return;
        }
        let mut v: CSiftTblVis = FromZeros::new_zeroed();
        let mut rloc = CRelFileLocator::default();
        {
            sift_rs_tbl_f2_vis_begin(ptr::from_mut(&mut v).cast(), r.cast(), s.cast());
            let o = col_delta_ops_init(ptr::from_mut(&mut v).cast());
            sift_f2_pg_rel_info(
                r.cast(),
                &mut rloc,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let j = sift_col_delta_judge(
                ptr::from_ref(&rloc).cast(),
                t,
                c,
                last,
                ptr::from_ref(&o).cast(),
            );
            *out = core::ptr::read(ptr::from_ref(&j));
        }
    }
}
