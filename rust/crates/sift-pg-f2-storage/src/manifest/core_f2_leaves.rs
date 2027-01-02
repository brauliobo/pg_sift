use crate::host::bindings;
use crate::manifest::core_f2::{sift_f2_maint_lock_release, sift_f2_maintenance_busy};
use crate::manifest::pg_io::CSiftXlog;
use crate::storage::{
    compact::runner::{drop_api, pg_try::CSiftCompactChain, plan_api},
    part::{base, prune::time_bounds},
    store::sift_f2_store_open,
};
use core::{
    ffi::{c_char, c_int, c_void},
    ptr,
};
use sift_abi::{HostMemCtx, HostReadStream, HostRel, ffi::CSiftExtent};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftPartDesc};
use sift_host::SiftError;
use sift_pg_base::{
    abi::consts::{ACCESS_EXCLUSIVE_LOCK, ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, SHARE_UPDATE_EXCLUSIVE_LOCK},
    guard::copy_opt,
    pg::{PgMcxtGuard, guard},
    zero::FromZeros,
};
use sift_pg_col::{
    am::{index_api, index_options::CSiftColRel},
    gran::chunk_api,
    host::types::{CChunk, CGranuleDesc, CSiftPart},
};
use sift_pg_sys::pg;
use sift_pg_table::cd::{api as cd_api, api_io};

const SIFT_BLK_SCOPE: u32 = 11;
const PG_IO_ALIGN_SIZE: usize = 4096;

macro_rules! rust_leaf {
    ($name:ident { $($f:ident: $t:ty),* $(,)? } => |$s:ident| guard $body:block) => {
        rust_leaf!($name { $($f: $t),* } => |$s| { guard(|| $body)?; Ok(()) });
    };
    ($name:ident { $($f:ident: $t:ty),* $(,)? } => |$s:ident| $body:block) => {
        #[derive(Debug, Default, Copy, Clone)]
        pub struct $name { $(pub $f: $t,)* }
        impl $name {
            #[inline]
            pub unsafe fn try_call(&mut self) -> Result<(), SiftError> {
                #[allow(unused_variables)] let $s = self;
                #[allow(unused_unsafe)] unsafe { $body }
            }
            #[inline]
            pub unsafe fn try_run(mut self) -> Result<Self, SiftError> { unsafe { self.try_call()? }; Ok(self) }
        }
    };
}
macro_rules! rust_peek {
    ($name:ident { $($f:ident: $t:ty),* $(,)? } => |$s:ident| $body:block) => {
        #[derive(Debug, Default, Copy, Clone)]
        pub struct $name { $(pub $f: $t,)* }
        impl $name {
            #[inline]
            pub unsafe fn read(&mut self) { #[allow(unused_variables)] let $s = self; #[allow(unused_unsafe)] unsafe { $body } }
        }
    };
}

rust_leaf!(Cf2WalStart { p1: *mut CSiftXlog, p0: *mut HostRel } => |s| guard {
    s.p1.write(CSiftXlog { index: s.p0, state: pg::GenericXLogStart(s.p0.cast()).cast(), ..CSiftXlog::default() });
});

rust_leaf!(Cf2WalRegister { p1: *mut u8, p0: *mut CSiftXlog, i0: i64, i1: i64 } => |s| guard {
    let (x, buf) = (&mut *s.p0, s.i0 as i32);
    if let Some(i) = (0..x.n.max(0) as usize).find(|&i| x.buf[i] == buf) {
        s.p1 = x.page[i].cast();
        return;
    }
    let page = pg::GenericXLogRegisterBuffer(x.state.cast(), buf, s.i1 as c_int);
    let idx = x.n as usize;
    (x.buf[idx], x.page[idx], x.full[idx]) = (buf, page, (s.i1 as c_int & pg::GENERIC_XLOG_FULL_IMAGE as c_int) != 0);
    x.n += 1;
    s.p1 = page.cast();
});

rust_leaf!(Cf2Gate { n0: u32 } => |s| {
    #[cfg(feature = "testing")]
    if let Some(&g) = [14, 15, 16, 17, 18].get(s.n0 as usize) {
        guard(|| sift_pg_base::pg::externs::sift_test_phase_wait(g))?;
    }
    Ok(())
});

rust_leaf!(Cf2ReuseLog { p0: *mut HostRel, p1: *mut sift_f2_fsm::wire::SiftFsmExtent, n0: u32 } => |s| guard {
    (bindings().crt.sift_fsm_struct_reuse_log)(s.p0, s.p1.cast(), s.n0);
});

rust_leaf!(Cf2Fence { u1: u64, p0: *mut HostRel, n0: u32, n1: u32, u0: u64 } => |s| guard {
    s.u1 = u64::from((bindings().scope.sift_f2s_bridge_fence)(s.p0.as_ref(), s.n0, s.n1, s.u0));
});

rust_leaf!(Cf2TryRelation { b0: bool, p0: *mut HostRel, b1: bool } => |s| guard {
    s.b0 = pg::ConditionalLockRelation(s.p0.cast(), if s.b1 { ACCESS_EXCLUSIVE_LOCK } else { EXCLUSIVE_LOCK });
});

rust_leaf!(Cf2TailView { p1: *mut sift_pg_table::types::CSiftPartTailView, p0: *mut HostRel, n0: u32, u0: u64, b0: bool, p2: *mut HostMemCtx, p4: *mut c_void, p3: *mut u32 } => |s| guard {
    let v = &mut *s.p1;
    let mut d = api_io::CSiftColDeltaDiskReader { rel: s.p0, part_id: s.n0, snap_manifest_ver: s.u0, head_mask: &raw mut v.cd_mask };
    if s.b0 {
        let r = sift_pg_table::leaf::cd_exec::sift_col_delta_disk_reader(&mut d);
        let (mut blks, mut ndir) = (ptr::null_mut(), 0);
        let _mcxt = PgMcxtGuard::switch(s.p2);
        s.p4 = cd_api::sift_cddir_chain_entries_cov(
            &raw const v.col_delta, &r, (&raw mut v.cd_entries).cast(), (&raw mut v.cd_cov).cast(),
            &raw mut v.ncd_cov, &raw mut v.cd_cov_complete, &mut blks, &mut ndir,
        ).cast_mut().cast();
        drop(_mcxt);
        (s.p3, v.ncd_entries) = (blks, i32::from(v.col_delta.npages));
    } else {
        v.cd_mask = api_io::sift_col_delta_head_mask(&mut d, ptr::from_ref(v).cast());
    }
});

rust_leaf!(Cf2TestPoint { n0: u32 } => |s| {
    #[cfg(feature = "testing")]
    {
        const PTS: [(&core::ffi::CStr, &str); 4] = [
            (c"manifest_reserve", "the extents of the commit find no room in the release queue"),
            (c"manifest_held", "the commit fails after its hold"),
            (c"bulk_extent", "the file grew and its high-water mark did not"),
            (c"chain_write", "a page of a new chain is not written"),
        ];
        if s.n0 == 4 {
            guard(|| (bindings().crt.sift_shm_manifest_test_postwal_fault)())?;
        } else if let Some(&(tok, msg)) = PTS.get(s.n0 as usize).filter(|(t, _)| crate::storage::l0::ops::pg::calls::test_fails(t)) {
            return Err(SiftError::host_sqlstate(
                sift_host::pg_consts::pg_sqlstate(b"53100"),
                format!("sift test: {msg} ({})", tok.to_string_lossy()),
            ));
        }
    }
    Ok(())
});

rust_leaf!(Cf2StoreContext { p1: *mut HostMemCtx, p2: *mut SiftPartDesc, p0: *mut HostRel, n2: u32, n1: u32, u0: u64, n0: u32, b0: bool, n3: u32, p3: *mut c_void, i0: i64 } => |s| guard {
    let _mcxt = PgMcxtGuard::switch(s.p1);
    let part = if !s.p2.is_null() { base::api::sift_part_open_desc(s.p0, s.p2.cast(), s.n2) } else { base::sift_part_open(s.p0, s.n1, s.u0, s.n2) };
    let mut n: c_int = 0;
    let tmp = if (*part).is_packed {
        ptr::null_mut()
    } else if s.n0 == SIFT_BLK_SCOPE {
        (bindings().scope.sift_scope_part_blocks)(s.p0.as_ref(), part.cast::<CSiftPart>().as_ref(), None, false, Some(&mut n))
    } else {
        base::api::sift_part_blocks(part.cast(), &mut n).cast()
    };
    (s.b0, s.n3) = ((*part).is_packed, (*part).header_blk);
    drop(_mcxt);
    if n > 0 && !tmp.is_null() {
        let dst = pg::palloc((n as usize) * size_of::<CSiftExtent>()).cast::<CSiftExtent>();
        copy_opt(tmp, dst, n as usize);
        (s.p3, s.i0) = (dst.cast(), i64::from(n));
    }
    pg::MemoryContextReset(s.p1.cast());
});

rust_leaf!(Cf2StoreOpen { p0: *mut HostRel, p1: *mut HostMemCtx, p2: *mut SiftPartDesc, n0: u32, p3: *mut c_void, i0: i64 } => |s| guard {
    let store = sift_f2_store_open(s.p0);
    let host = &*(*store).host;
    if host.reclaim_dead_blobs.is_some() && host.release_wide_ref.is_some() {
        let mut wide = sift_pg_core::sys::root::extent::SiftExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
        let _mcxt = PgMcxtGuard::switch(s.p1);
        let raw = crate::storage::l0::gbuf::pin_cache::sift_f2_pin_open(s.p0, store.cast(), s.p2.cast(), s.n0);
        let pin = crate::storage::root::stor::gbuf::sift_f2_pin_hold(&*raw.cast());
        drop_api::sift_part_wide_extents(s.p0, store.cast(), pin.cast(), &mut wide);
        crate::storage::root::stor::gbuf::sift_f2_pin_unhold(pin);
        drop(_mcxt);
        if wide.n > 0 && !wide.ext.is_null() {
            let dst = pg::palloc((wide.n as usize) * size_of::<CSiftExtent>()).cast::<CSiftExtent>();
            copy_opt(wide.ext.cast::<CSiftExtent>(), dst, wide.n as usize);
            (s.p3, s.i0) = (dst.cast(), i64::from(wide.n));
        }
        pg::MemoryContextReset(s.p1.cast());
    }
});

rust_leaf!(Cf2DeltaExtents { p0: *mut HostRel, n0: u32, b0: bool, p1: *mut SiftColDeltaAnchor, p2: *mut c_void, i0: i64 } => |s| guard {
    let mut disk = api_io::CSiftColDeltaDiskReader { rel: s.p0, part_id: s.n0, snap_manifest_ver: 0, head_mask: ptr::null_mut() };
    let reader = sift_pg_table::leaf::cd_exec::sift_col_delta_disk_reader(&mut disk);
    let mut chain: crate::manifest::col_delta::CSiftColDeltaChain = FromZeros::new_zeroed();
    s.b0 = !crate::manifest::fm_entry::sift_col_delta_chain_read(s.p1.cast(), (&raw const reader).cast(), &mut chain).is_null();
    if !s.b0 {
        let mut n: c_int = 0;
        s.p2 = cd_api::sift_col_delta_chain_extents((&raw const chain).cast(), &mut n).cast();
        s.i0 = i64::from(n);
        crate::manifest::col_delta::chain::sift_col_delta_chain_free(&mut chain);
    }
});

rust_leaf!(Cf2VacuumDelay {} => |_s| guard { pg::vacuum_delay(); });
rust_leaf!(Cf2Extend { i0: i64, p0: *mut HostRel, n0: u32 } => |s| guard { s.i0 = i64::from((bindings().crt.sift_extend_zeroed_to)(s.p0, s.n0)); });
rust_leaf!(Cf2LogPages { p0: *mut HostRel, p1: *mut c_void, p2: *mut *mut u8, i0: i64 } => |s| guard { (bindings().crt.sift_log_pages)(s.p0, s.p1.cast(), s.p2.cast(), s.i0 as c_int); });
rust_leaf!(Cf2DiskFull { n0: u32 } => |s| guard { #[cfg(feature = "testing")] (bindings().crt.sift_test_check_disk_full)(s.n0); });
rust_leaf!(Cf2Prepare { p0: *mut HostRel } => |s| guard { (bindings().crt.sift_extension_prepare)(s.p0); });
rust_leaf!(Cf2AlignedBlocks { p0: *mut c_void, i0: i64 } => |s| {
    let bytes = usize::try_from(s.i0).unwrap_or(0).saturating_mul(sift_f2_wire::page::BLCKSZ);
    s.p0 = sift_pg_base::pg::gateway::palloc_aligned_checked(bytes, PG_IO_ALIGN_SIZE, false)?.cast();
    Ok(())
});

rust_leaf!(Cf2StreamNext { p0: *mut HostReadStream, i0: i64, p3: *mut crate::manifest::rt::io_meta::CSiftIoBufMeta, p1: *mut HostRel, n0: u32, b0: bool, b1: bool, p2: *mut c_void } => |s| guard {
    if !s.p0.is_null() {
        let mut pb: *mut c_void = ptr::null_mut();
        let b = pg::read_stream_next_buffer(s.p0.cast(), &mut pb);
        s.i0 = i64::from(b);
        if b != 0 && !pb.is_null() { s.p3.write(pb.cast::<crate::manifest::rt::io_meta::CSiftIoBufMeta>().read()); }
    } else {
        let mode = if s.b0 { pg::ReadBufferMode::RBM_ZERO_AND_LOCK } else { pg::ReadBufferMode::RBM_NORMAL };
        let bas = if s.b1 { sift_pg_base::pg::externs::sift_maint_ring.cast() } else { s.p2.cast() };
        s.i0 = i64::from(pg::ReadBufferExtended(s.p1.cast(), pg::ForkNumber::MAIN_FORKNUM, s.n0, mode, bas));
    }
});

rust_leaf!(Cf2CompactCut { b1: bool, p0: *mut HostRel, b0: bool, u0: u64, p1: *mut SiftPartDesc, i0: i64, b3: bool, b2: bool, n0: u32 } => |s| guard {
    let mut cnt: c_int = 0;
    if s.b1 {
        let cut = if index_api::sift_col_is_index(s.p0) {
            time_bounds::sift_f2_rel_cut(crate::storage::root::rel::rel::sift_f2_rel(s.p0).cast())
        } else {
            time_bounds::sift_f2_store_cut(sift_f2_store_open(s.p0).cast())
        };
        let ch = CSiftCompactChain { l0_crowded: s.b0, rel: s.p0, part_id: s.u0, ..FromZeros::new_zeroed() };
        let _ = plan_api::sift_compact_plan_chained_cut(s.p1.cast(), s.i0 as c_int, u64::MAX, (&raw const cut).cast(), &ch, &mut cnt);
        s.b3 = cnt > 0;
    }
    if s.b2 {
        let _ = plan_api::sift_compact_candidates(s.p1.cast(), s.i0 as c_int, &mut cnt);
        s.n0 = u32::from(cnt > 0);
    }
});

rust_leaf!(Cf2OpenPart { u1: u64, p0: *mut HostRel, n0: u32, u0: u64, b0: bool, n1: u32 } => |s| guard {
    let mut cur = true;
    s.u1 = (*base::sift_part_open(s.p0, s.n0, s.u0, 0)).hdr().stream_bytes;
    s.b0 = (bindings().scope.sift_f2_scope_current_nowait)(s.p0.as_ref(), s.n1 as i32, Some(&mut cur)) && !cur;
});

rust_leaf!(Cf2Heap { p0: *mut HostRel, b0: bool, b1: bool } => |s| guard {
    let pg_rel = s.p0.cast::<pg::RelationData>();
    let relid = pg::RelationGetRelid(pg_rel);
    let heapoid = if s.b0 { (*(*pg_rel).rd_index).indrelid } else { relid };
    if s.b0 { (bindings().crt.sift_check_maintain)(relid); } else { (bindings().crt.sift_inspect_maintain_table_acl)(s.p0); }
    if !sift_f2_maintenance_busy(s.p0) && pg::ConditionalLockPage(pg_rel, 0xFFFF_F800, EXCLUSIVE_LOCK) {
        s.b1 = pg::ConditionalLockRelationOid(heapoid, SHARE_UPDATE_EXCLUSIVE_LOCK);
        if !s.b1 { sift_f2_maint_lock_release(&*s.p0); }
    }
});

rust_leaf!(Cf2OpenRelation { p0: *mut HostRel, b0: bool, n0: u32 } => |s| {
    let opened = guard(|| {
        let tup = pg::SearchSysCache1(pg::SysCacheIdentifier::RELOID, s.n0 as usize);
        if tup.is_null() { return ptr::null_mut(); }
        pg::ReleaseSysCache(tup);
        if s.b0 { pg::index_open(s.n0, ACCESS_SHARE_LOCK) } else { pg::relation_open(s.n0, ACCESS_SHARE_LOCK) }.cast::<HostRel>()
    })?;
    if opened.is_null() {
        return Err(SiftError::host_sqlstate(sift_host::pg_consts::ERRCODE_UNDEFINED_TABLE, format!("relation with OID {} does not exist", s.n0)));
    }
    s.p0 = opened;
    Ok(())
});

rust_leaf!(Cf2ReadGranule { p0: *mut HostRel, p1: *mut CSiftPart, p2: *mut u64 } => |s| guard {
    let mut gd: CGranuleDesc = FromZeros::new_zeroed();
    let rec = chunk_api::sift_part_read_granule(s.p0, s.p1.cast(), 0, &mut gd);
    let v = chunk_api::sift_granule_open_part(s.p0, s.p1.cast(), rec, gd.data_len, &gd);
    for i in 0..((*v.hdr).nchunks as c_int) {
        let mut ch: CChunk = FromZeros::new_zeroed();
        chunk_api::sift_chunk_open((&raw const v).cast(), i, (&raw mut ch).cast());
        *s.p2.add(crate::manifest::core_walk_meta::sift_rs_f2_codec_class((*ch.ref_).enc) as usize) += 1;
    }
});

rust_leaf!(Cf2QualifiedName { p1: *mut c_char, p0: *mut HostRel } => |s| guard {
    let pg_rel = s.p0.cast::<pg::RelationData>();
    s.p1 = pg::quote_qualified_identifier(pg::get_namespace_name((*(*pg_rel).rd_rel).relnamespace), pg::RelationGetRelationName(pg_rel));
});

rust_leaf!(Cf2ScopeCount { n0: u32, p0: *mut HostRel } => |s| guard {
    s.n0 = (*index_api::sift_col_rel(s.p0).cast::<CSiftColRel>()).nscope as u32;
});

#[cfg(feature = "testing")]
fn cf2_visit_idx(idx: usize) {
    const DOMS: &str = "core.fsm.reclaim core.fsm.directory core.manifest.retire col.tail.rehome core.manifest.inspect core.manifest.publish core.manifest.ownership core.manifest.stream col.derived.inputs core.cache.eviction";
    const SPEC: &str = "0:fsm_queue_summarize 0:fsm_xlog_release_own 1:reclaim_head 1:fsm_reclaim_batch 1:queue_head_record \
        2:fsm_stage_batch 2:fence_batch 2:fsm_attach_batches 0:orphan_runs 0:release_orphans 3:fsm_rehome_cut 0:note_page \
        1:read_tree 1:fsm_queue_load 1:fsm_queue_select 0:queue_summary 0:fsm_quarantine_refresh 1:repair_path 1:write_tree \
        0:fsm_coalesce_classes 0:fsm_coalesce_classes 4:mf_read_image 4:mf_read_page 5:mf_publish 2:discard_staged \
        2:mf_retire_init 2:mf_prepare_retire 5:edit_parts 5:manifest_batch_begin 5:batch_current 5:retire_list \
        5:manifest_batch_end 4:manifest_check 6:walk_root 6:walk_node 4:check_owner_slots 7:source_delta 7:source_edit \
        7:source_next 6:append_edit 5:mf_batch_owners 6:prepare_owners 6:sort_edits 6:apply_page 6:rewrite_node \
        8:ensure_inputs 0:repack_lists 0:plan_slab_move 0:finish_run 0:fsm_sort_begin 0:split_runs 0:fsm_queue_summarize \
        0:fsm_repack_lists_newlog_try 0:fsm_repack_write_try 0:add_orphans 0:coalesce 0:cut_into_classes \
        6:flush_run 6:merge_pair 6:advance 0:merge_runs 9:col_delta_part_map_unref 9:col_delta_part_map_ref";
    static MAP: std::sync::OnceLock<Vec<usize>> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        let doms: Vec<&[u8]> = DOMS.split(' ').map(str::as_bytes).collect();
        SPEC.split_whitespace()
            .map(|tok| {
                tok.split_once(':')
                    .and_then(|(d, name)| {
                        let dom = doms.get(d.as_bytes().first().copied()?.wrapping_sub(b'0') as usize)?;
                        (bindings().crt.sift_resolve_resource_id)(dom, format!("{name}.visits").as_bytes())
                    })
                    .unwrap_or(usize::MAX)
            })
            .collect()
    });
    if let Some(&rid) = map.get(idx).filter(|&&r| r != usize::MAX) {
        (bindings().crt.sift_inc_resource_visit)(rid);
    }
}

rust_peek!(PeekPhase { n0: u32, n1: u32 } => |s| {
    #[cfg(feature = "testing")]
    match (s.n0, s.n1) {
        (0, id) => {
            if (1..=21).contains(&id) { cf2_visit_idx((id - 1) as usize); }
            if id == 9 { cf2_visit_idx(54); }
            if id == 20 || id == 21 { cf2_visit_idx(55); }
            if id == 21 { cf2_visit_idx(56); }
        }
        (1, id) => {
            if (1..=25).contains(&id) { cf2_visit_idx(21 + (id - 1) as usize); }
            if id == 22 { for k in 57..=59 { cf2_visit_idx(k); } }
        }
        (2, id) => {
            if id < 8 { cf2_visit_idx(46 + id as usize); }
            if id == 3 { cf2_visit_idx(60); }
        }
        (3, k) => cf2_visit_idx(if k == 0 { 61 } else { 62 }),
        _ => {}
    }
});

rust_peek!(PeekPage { p0: *mut u8, i0: i64 } => |s| { s.p0 = pg::BufferGetPage(s.i0 as pg::Buffer).cast(); });
rust_peek!(PeekLimit { i1: i64, i0: i64, i2: i64 } => |s| {
    s.i1 = sift_pg_base::c::sift_host_limit_get(if s.i0 == 0 { c"fsm_release_batch" } else { c"owner_run" }.as_ptr(), s.i2);
});
