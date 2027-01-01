use crate::cd::dir_cov_pg::CSiftColDeltaPrune;
use crate::cd::maint::{McCollectPageCtx, sift_rs_mc_collect_page};
use crate::cd::mapcache::{CMapGenResult, CSiftColDeltaWatch, sift_col_delta_part_map_unref, sift_r3_mc_map_ref};
use crate::cd::watch::sift_rs_col_delta_watch_set;
use crate::cd::watch::{CSiftColDeltaWatchRead, sift_col_delta_watch_cover};
use crate::cd::xlog::CSiftColDeltaAnchor;
use crate::common::SIFT_CD_ATT_TID_REMAP;
use crate::host::{sift_col_delta_collected, sift_col_delta_collector_free};
use crate::types::CSiftColDeltaCollector;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::c::sift_host_free;
use sift_table_f2::col_delta::chain::McGenTracker;

#[repr(C)]
struct McNews {
    vis: *mut c_void,
    sk_ctx: *mut c_void,
    sk_fn: unsafe extern "C" fn(*mut c_void, u32) -> bool,
    settled_through: u32,
    c: Option<OwnedCollector>,
    tail: OwnedCollector,
    gens: McGenTracker<OwnedCollector>,
    ops: CSiftColDeltaOps,
    tail_ops: CSiftColDeltaOps,
    spg: u64,
    rpg: u64,
    rng: u32,
    g: u32,
    sg: u32,
    cut_pg: *mut c_char,
    cut_blk: u32,
    cut_used: u32,
}
use crate::host::sift_col_delta_collector_new;
use crate::leaf::cd_exec::{CSiftColDeltaOps, col_delta_ops_init, col_delta_ops_make};
use crate::leaf::cd_fold::{PageVisit, WatchVisitFn};
use crate::leaf::cd_maint::{
    CdMcWatchReadReq, cd_mc_map_with_try, cd_mc_watch_read_try, cd_mem_trim, cd_page_chain_pages, mc_s_vis_cb,
};
use sift_pg_base::pg::borrow::PgRef;
/// A part map the caller holds a reference on, or none.
unsafe fn part_map<'a>(map: *mut c_void) -> Option<PgRef<'a, crate::types::CSiftColDeltaPartMap>> {
    unsafe { PgRef::from_raw(map.cast()) }
}
unsafe extern "C" fn mc_for_gen_cb(ctx: *mut c_void, pg: u64, gid: u32) -> *mut c_void {
    unsafe {
        let gens = &mut *ctx.cast::<McGenTracker<OwnedCollector>>();
        gens.get_or_insert(pg, gid, OwnedCollector::new).0.get().cast()
    }
}
unsafe extern "C" fn mc_collect_cb(arg: *mut c_void, blk: u32, pg: *const c_char, from: u32) -> bool {
    unsafe {
        let n = &mut *arg.cast::<McNews>();
        let mut ok = false;
        crate::common::rs_void(ptr::null_mut(), |eb| {
            sift_rs_mc_collect_page(McCollectPageCtx {
                blk,
                pg,
                from,
                spg: n.spg,
                rpg: n.rpg,
                rng: n.rng,
                g: n.g,
                sg: n.sg,
                sk_fn: n.sk_fn as *const () as *const c_void,
                sk_ctx: n.sk_ctx,
                c: n.c.as_ref().map_or(ptr::null_mut(), |c| c.0.get()),
                tail: n.tail.0.get(),
                ops: ptr::from_ref(&n.ops).cast(),
                tail_ops: ptr::from_ref(&n.tail_ops).cast(),
                for_gen_fn: mc_for_gen_cb as *const () as *const c_void,
                for_gen_ctx: ptr::from_mut(&mut n.gens).cast(),
                cut_pg_io: &mut n.cut_pg,
                cut_blk_io: &mut n.cut_blk,
                cut_used_io: &mut n.cut_used,
                ok_out: &mut ok,
                err: eb,
            })
        });
        ok
    }
}
struct OwnedCollector(Cell<*mut CSiftColDeltaCollector>);
impl OwnedCollector {
    fn new() -> Self {
        Self(Cell::new(sift_col_delta_collector_new().cast()))
    }
    fn release(&self) {
        let c = self.0.replace(ptr::null_mut());
        if c.is_null() {
            return;
        }
        unsafe {
            let n = sift_col_delta_collected(c);
            sift_col_delta_collector_free(c);
            if n >= 2048 {
                crate::host::sift_mem_release_os((n as usize) * 32);
                cd_mem_trim(256 * 1024);
            }
        }
    }
}
impl Drop for OwnedCollector {
    fn drop(&mut self) {
        self.release();
    }
}
impl Drop for McNews {
    fn drop(&mut self) {
        if !self.cut_pg.is_null() {
            unsafe { sift_host_free(self.cut_pg) };
        }
    }
}
#[derive(Debug)]
pub(super) struct SlotBuild {
    pub gens: Vec<CMapGenResult>,
    pub skipped_bloom: u64,
    pub cut: bool,
    pub settled_through: u32,
    pub stmt_map: *mut c_void,
}
impl Drop for SlotBuild {
    fn drop(&mut self) {
        unsafe {
            for g in &self.gens {
                sift_col_delta_part_map_unref(g.map.cast());
            }
            if !self.stmt_map.is_null() {
                sift_col_delta_part_map_unref(self.stmt_map.cast());
            }
        }
    }
}
#[derive(Debug)]
pub(super) struct McBuildSlotCtx<'a> {
    pub rel: *mut HostRel,
    pub e: *const c_void,
    pub vt: *const c_void,
    pub ver: u64,
    pub vis: *mut c_void,
    pub a: &'a CSiftColDeltaAnchor,
    pub spg: u64,
    pub rpg: u64,
    pub ng: u32,
    pub g: u32,
    pub sg: u32,
    pub bbloom: u64,
    pub w: &'a mut CSiftColDeltaWatch,
    pub bmap: *mut c_void,
    pub bgens: &'a [CMapGenResult],
    pub bst: u32,
    pub sk_ctx: *mut c_void,
    pub sk_fn: unsafe extern "C" fn(*mut c_void, u32) -> bool,
}
pub(super) unsafe fn mc_build_slot_rs(
    McBuildSlotCtx {
        rel,
        e,
        vt,
        ver,
        vis,
        a,
        spg,
        rpg,
        ng,
        g,
        sg,
        bbloom,
        w,
        bmap,
        bgens,

        bst,
        sk_ctx,
        sk_fn,
    }: McBuildSlotCtx<'_>,
) -> Result<Option<SlotBuild>, SiftError> {
    unsafe {
        cd_mem_trim(256 * 1024);
        let mut n = McNews {
            vis,
            sk_ctx,
            sk_fn,
            settled_through: bst,
            c: (spg != 0).then(OwnedCollector::new),
            tail: OwnedCollector::new(),
            gens: McGenTracker::new(),
            ops: col_delta_ops_init(None),
            tail_ops: col_delta_ops_init(None),
            spg,
            rpg,
            rng: ng,
            g,
            sg,
            cut_pg: ptr::null_mut(),
            cut_blk: 0,
            cut_used: 0,
        };
        n.ops = col_delta_ops_make(Some(&mut n), mc_s_vis_cb);
        n.tail_ops = col_delta_ops_init(vis.cast::<crate::types::CSiftTblVis>().as_mut());
        let tid_bit = 1u64 << ((SIFT_CD_ATT_TID_REMAP as i32) & 63);
        let pr = CSiftColDeltaPrune {
            part_gen: spg,
            attnum_bloom: if bbloom == u64::MAX { 0 } else { bbloom | tid_bit },
            by_granule: sg != u32::MAX,
            granule_lo: sg,
            granule_hi: sg,
        };
        let mut r = CSiftColDeltaWatchRead::default();
        let adv = cd_mc_watch_read_try(
            CdMcWatchReadReq {
                rel: &*rel,
                entry: &*e.cast(),
                vt: vt.cast::<crate::types::CSiftPartTailView>().as_ref(),
                ver,
                anchor: a,
                watch: w,
                prune: &pr,
                visit: PageVisit::new(mc_collect_cb as WatchVisitFn, &mut n),
            },
            &mut r,
        )?;
        if !adv {
            return Ok(None);
        }
        let mut result = SlotBuild {
            skipped_bloom: r.skipped_bloom,
            cut: !n.cut_pg.is_null(),
            settled_through: n.settled_through,
            gens: Vec::new(),
            stmt_map: ptr::null_mut(),
        };
        let mut req_base = bmap;
        let has_cut = !n.cut_pg.is_null();
        if has_cut {
            let cp = cd_page_chain_pages(&*n.cut_pg.cast());
            sift_col_delta_watch_cover(
                w,
                &r,
                cp,
                n.cut_blk,
                sift_pg_base::guard::opt_slice(n.cut_pg.cast(), sift_abi::SIFT_RS_BLCKSZ),
                n.cut_used,
            );
            sift_host_free(n.cut_pg);
            n.cut_pg = ptr::null_mut();
        } else {
            sift_rs_col_delta_watch_set(w, i32::from(a.npages), &r);
        }

        let mut store = |pg, base: *mut c_void, collector: &OwnedCollector, count| -> Result<(), SiftError> {
            let col = PgRef::from_raw(collector.0.get().cast()).ok_or_else(|| SiftError::invariant("no collector"))?;
            let map = cd_mc_map_with_try(part_map(base), !base.is_null(), col, pg, count)?;
            let map = map.map_or(ptr::null_mut(), |m| m.as_ptr().cast::<c_void>());
            collector.release();
            let map_bytes = map.cast::<crate::types::CSiftColDeltaPartMap>().as_ref().map_or(0, |map| map.bytes);
            result.gens.push(CMapGenResult { part_gen: pg, map, map_bytes });
            if pg == rpg || spg != 0 {
                req_base = map;
            }
            Ok(())
        };
        if let Some(c) = &n.c {
            store(spg, bmap, c, ng)?;
        } else {
            for &(pg, ref collector, max_granule) in n.gens.as_slice() {
                let base = if pg == rpg && !bmap.is_null() {
                    bmap
                } else {
                    bgens.iter().find(|g| g.part_gen == pg).map_or(ptr::null_mut(), |g| g.map)
                };
                let count = base.cast::<crate::types::CSiftColDeltaPartMap>().as_ref().map_or(0, |map| map.ngranules);
                store(pg, base, collector, count.max(max_granule + 1))?;
            }
        }
        if !req_base.is_null() {
            let count = (*req_base.cast::<crate::types::CSiftColDeltaPartMap>()).ngranules;
            if count > ng {
                return Ok(None);
            }
        }
        if sift_col_delta_collected(n.tail.0.get()) == 0 {
            sift_r3_mc_map_ref(part_map(req_base));
            result.stmt_map = req_base;
        } else {
            let col = PgRef::from_raw(n.tail.0.get().cast()).ok_or_else(|| SiftError::invariant("no collector"))?;
            let map = cd_mc_map_with_try(part_map(req_base), false, col, rpg, ng)?;
            result.stmt_map = map.map_or(ptr::null_mut(), |m| m.as_ptr().cast());
        }
        Ok(Some(result))
    }
}
