use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc};
use crate::f2::storage::abi::consts::{SIFT_COL_TID_IDX, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT};
use crate::f2::storage::abi::granule::{CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPart};
use crate::f2::storage::build::du::WriteDeletes;
use crate::f2::storage::granule::core::sift_rs_granule_open_part;
use crate::f2::storage::granule::part::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_read_vers,
};
use crate::f2::storage::granule::part::{CLazyGranule, part_ngranules};
use crate::f2::storage::l0::gbuf::gbuf::{sift_f2_gbuf_bytes, sift_f2_gbuf_ref, sift_f2_gbuf_unref, sift_r3_gbuf_tids};
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_mark_scan, sift_f2_pin_release};
use crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_init_sliced;
use crate::f2::storage::part::base::part_ncols;
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageAccess, StorageMetadata, StoreLayout, pg_rs_call_result,
    stor_mcxt_alloc_zero, stor_mcxt_create,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::handles::{SiftF2GranuleBuf, SiftF2PartPin};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_base::pg::dlist;
use sift_pg_base::pg::{RelFields as _, xact};
use sift_pg_sys::pg::{dlist_head, dlist_node};

const SIFT_CACHE_CLS_PIN: c_int = 1;

#[repr(C)]
#[derive(Debug)]
pub struct CGbufPinSlot {
    pub pin: *mut u8,
    pub slot: *mut *mut u8,
    pub node: dlist_node,
}

#[repr(C)]
struct GbufFull {
    _pad0: u64,
    refcnt: u32,
    _pad1: u32,
    cx: *mut HostMemCtx,
    store: *mut c_void,
    pin: *mut CSiftF2PartPin,
    pin_slot: CGbufPinSlot,
    gid: u32,
    nrows: u16,
    ncols: u16,
    rec: *mut c_char,
    _pad2: [u8; 24],
    view: CGranuleView,
    gdesc: CGranuleDesc,
    _tids: *mut u64,
    vers: *mut c_void,
    sxmin: u32,
    scmin: u32,
    single_xact: bool,
    all_frozen: bool,
    _pad3: [u8; 6],
    col_dec: *mut bool,
    col_i: *mut *mut i64,
    col_f: *mut *mut f64,
    col_s: *mut *mut CStrCell,
    col_tag: *mut *mut u8,
    col_isnull: *mut *mut bool,
    _patch: [*mut c_void; 2],
    lazy: *mut CLazyGranule,
    _pad4: [u8; 56],
    subid: u32,
    on_xact: bool,
    _pad5: [u8; 3],
    ext_holds: i32,
    _pad6: u32,
}

const _: () = {
    assert!(size_of::<CSiftF2PartPin>() == 720);
    assert!(offset_of!(CSiftPart, pin) == 104);
    assert!(size_of::<GbufFull>() == 416);
    assert!(offset_of!(GbufFull, refcnt) == 8);
    assert!(offset_of!(GbufFull, cx) == 16);
    assert!(offset_of!(GbufFull, store) == 24);
    assert!(offset_of!(GbufFull, pin) == 32);
    assert!(offset_of!(GbufFull, pin_slot) == 40);
    assert!(offset_of!(GbufFull, gid) == 72);
    assert!(offset_of!(GbufFull, nrows) == 76);
    assert!(offset_of!(GbufFull, ncols) == 78);
    assert!(offset_of!(GbufFull, rec) == 80);
    assert!(offset_of!(GbufFull, view) == 112);
    assert!(offset_of!(GbufFull, gdesc) == 176);
    assert!(offset_of!(GbufFull, vers) == 248);
    assert!(offset_of!(GbufFull, sxmin) == 256);
    assert!(offset_of!(GbufFull, scmin) == 260);
    assert!(offset_of!(GbufFull, single_xact) == 264);
    assert!(offset_of!(GbufFull, all_frozen) == 265);
    assert!(offset_of!(GbufFull, col_dec) == 272);
    assert!(offset_of!(GbufFull, col_isnull) == 312);
    assert!(offset_of!(GbufFull, lazy) == 336);
    assert!(offset_of!(GbufFull, subid) == 400);
    assert!(offset_of!(GbufFull, on_xact) == 404);
    assert!(offset_of!(GbufFull, ext_holds) == 408);
};

sift_pg_base::pg_backend_local! {
    static XACT_GBUFS: RefCell<Vec<*mut GbufFull>> = const { RefCell::new(Vec::new()) };
    static XACT_PINS: RefCell<Vec<*mut CSiftF2PartPin>> = const { RefCell::new(Vec::new()) };
}
enum Reset<'a> {
    Pin(&'a mut CSiftF2PartPin),
    Buffer(&'a mut GbufFull),
}
impl Reset<'_> {
    unsafe fn register(self) -> Result<(), SiftError> {
        let mut r = StorageAccess { kind: 3, ..Default::default() };
        match self {
            Self::Pin(pin) => {
                r.relation = pin.cx.cast();
                r.context = sift_r3_pin_gone_cb as *mut _;
                r.source = ptr::from_mut(&mut pin.gone).cast();
                r.result = ptr::from_mut(pin).cast();
            }
            Self::Buffer(gb) => {
                r.relation = gb.cx.cast();
                r.context = sift_r3_gbuf_gone_cb as *mut _;
                r.result = ptr::from_mut(gb).cast();
            }
        }
        unsafe { r.access_result() }
    }
}
impl GbufFull {
    unsafe fn attach(&mut self, pin: &SiftF2PartPin) {
        self.pin = pin.as_ptr().cast();
        self.pin_slot.slot = ptr::from_mut(&mut self.pin).cast();
        unsafe { pin_slot_attach(pin, &mut self.pin_slot) }
    }
}
pub(crate) unsafe fn pin_slot_attach(pin: &SiftF2PartPin, s: &mut CGbufPinSlot) {
    unsafe {
        let p = pin.as_ptr().cast::<CSiftF2PartPin>();
        s.pin = p.cast();
        dlist::push_last(&raw mut (*p).holds as *mut dlist_head, &raw mut s.node);
    }
}
impl CGbufPinSlot {
    pub(crate) unsafe fn release(&mut self) {
        unsafe {
            let pin = self.pin.cast::<CSiftF2PartPin>();
            if !pin.is_null() {
                pin_slot_detach(self);
                (*pin).ext_holds -= 1;
                sift_f2_pin_release(pin.cast());
            }
        }
    }
}
pub(crate) unsafe fn pin_slot_detach(s: &mut CGbufPinSlot) {
    unsafe {
        if s.pin.is_null() {
            return;
        }
        dlist::unlink(&raw mut s.node);
        if let Some(sl) = s.slot.as_mut() {
            *sl = ptr::null_mut();
        }
        s.pin = ptr::null_mut();
        s.slot = ptr::null_mut();
    }
}
enum Resource<'a> {
    Pin(&'a SiftF2PartPin),
    Buffer(&'a SiftF2GranuleBuf),
}
impl Resource<'_> {
    unsafe fn owner_op(&self, kind: i32) {
        let (buffer, object) = match self {
            Self::Pin(p) => (0, p.as_ptr().cast::<c_void>()),
            Self::Buffer(g) => (1, g.as_ptr().cast()),
        };
        let mut r = StorageMetadata {
            result_code: kind,
            kind: 10,
            mode: buffer,
            relation: object.cast(),
            ..Default::default()
        };
        unsafe { r.inspect() };
    }
}
/* ---- Direct C-ABI ResourceOwner & SubXact callbacks/exports ---- */
pub unsafe extern "C" fn sift_r3_pin_hold_gone_cb(pin: *mut SiftF2PartPin) {
    unsafe {
        (*pin.cast::<CSiftF2PartPin>()).ext_holds -= 1;
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_hold_gone_cb(gb: *mut c_void) {
    unsafe {
        (*gb.cast::<GbufFull>()).ext_holds -= 1;
        sift_f2_gbuf_unref(&*gb.cast());
    }
}
pub unsafe extern "C" fn sift_f2_pin_hold(pin: &SiftF2PartPin) -> *mut SiftF2PartPin {
    unsafe {
        Resource::Pin(pin).owner_op(2);
        (*pin.as_ptr().cast::<CSiftF2PartPin>()).ext_holds += 1;
        Resource::Pin(pin).owner_op(0);
    }
    pin.as_ptr()
}
pub unsafe fn sift_f2_pin_hold_ref(pin: &SiftF2PartPin) {
    unsafe {
        Resource::Pin(pin).owner_op(2);
        let held = &(*pin.as_ptr().cast::<CSiftF2PartPin>()).refcnt;
        held.set(held.get() + 1);
        sift_f2_pin_hold(pin);
    }
}
pub unsafe fn sift_f2_pin_disown(pin: &SiftF2PartPin) {
    unsafe {
        (*pin.as_ptr().cast::<CSiftF2PartPin>()).ext_holds -= 1;
        Resource::Pin(pin).owner_op(1);
    }
}
pub unsafe extern "C" fn sift_f2_pin_unhold(pin: *mut SiftF2PartPin) {
    unsafe {
        sift_f2_pin_disown(&*pin);
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_hold(gb: &SiftF2GranuleBuf) -> *mut SiftF2GranuleBuf {
    unsafe {
        Resource::Buffer(gb).owner_op(2);
        (*gb.as_ptr().cast::<GbufFull>()).ext_holds += 1;
        Resource::Buffer(gb).owner_op(0);
    }
    gb.as_ptr()
}
pub unsafe extern "C" fn sift_f2_gbuf_hold_ref(gb: &SiftF2GranuleBuf) -> *mut SiftF2GranuleBuf {
    unsafe {
        Resource::Buffer(gb).owner_op(2);
        sift_f2_gbuf_ref(&*gb.as_ptr().cast());
        sift_f2_gbuf_hold(gb)
    }
}
pub unsafe fn sift_f2_gbuf_unhold(gb: &SiftF2GranuleBuf) {
    unsafe {
        (*gb.as_ptr().cast::<GbufFull>()).ext_holds -= 1;
        Resource::Buffer(gb).owner_op(1);
        sift_f2_gbuf_unref(&*gb.as_ptr().cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_on_xact_end() {
    unsafe {
        XACT_GBUFS.with(|v| {
            for gb in v.borrow_mut().drain(..) {
                (*gb).on_xact = false;
            }
        });
        XACT_PINS.with(|v| {
            for pin in v.borrow_mut().drain(..) {
                (*pin).on_xact_list = false;
            }
        });
    }
}
struct Subtransaction {
    commit: bool,
    current: u32,
    parent: u32,
}

impl Subtransaction {
    fn release(&self, owner: &mut u32, external_holds: i32, tracked: &mut bool) -> bool {
        if *owner < self.current {
            return false;
        }
        if self.commit {
            *owner = self.parent;
            return false;
        }
        if external_holds != 0 {
            return false;
        }
        *tracked = false;
        true
    }
}

pub unsafe extern "C" fn sift_r3_gbuf_on_subxact(is_commit: bool, my_sub: u32, par_sub: u32) {
    unsafe {
        let sub = Subtransaction { commit: is_commit, current: my_sub, parent: par_sub };
        let to_drop_gb: Vec<(*mut HostMemCtx, usize)> = XACT_GBUFS.with(|v| {
            v.borrow_mut()
                .extract_if(.., |&mut g| sub.release(&mut (*g).subid, (*g).ext_holds, &mut (*g).on_xact))
                .map(|gb| ((*gb).cx, sift_f2_gbuf_bytes(&*gb.cast())))
                .collect()
        });
        for (cx, bytes) in to_drop_gb {
            (crate::host::bindings().crt.sift_cache_delete_context)(cx);
            (crate::host::bindings().crt.sift_mem_release_os)(bytes);
        }
        let to_drop_pin: Vec<*mut HostMemCtx> = XACT_PINS.with(|v| {
            v.borrow_mut()
                .extract_if(.., |&mut p| sub.release(&mut (*p).subid, (*p).ext_holds, &mut (*p).on_xact_list))
                .map(|pin| (*pin).cx)
                .collect()
        });
        for cx in to_drop_pin {
            (crate::host::bindings().crt.sift_cache_delete_context)(cx);
        }
    }
}
fn ensure_xact_hooks() {
    let mut r = StorageMetadata { kind: 10, result_code: 3, ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2_gbuf_track_xact(gb: &SiftF2GranuleBuf) {
    unsafe {
        ensure_xact_hooks();
        let p = gb.as_ptr().cast::<GbufFull>();
        (*p).subid = xact::current_subxact();
        if !core::mem::replace(&mut (*p).on_xact, true) {
            XACT_GBUFS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_gbuf_untrack_xact(gb: &SiftF2GranuleBuf) {
    unsafe {
        let p = gb.as_ptr().cast::<GbufFull>();
        if core::mem::take(&mut (*p).on_xact) {
            XACT_GBUFS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub unsafe fn sift_f2_pin_track_xact(pin: &SiftF2PartPin) {
    unsafe {
        ensure_xact_hooks();
        let p = pin.as_ptr().cast::<CSiftF2PartPin>();
        (*p).subid = xact::current_subxact();
        if !core::mem::replace(&mut (*p).on_xact_list, true) {
            XACT_PINS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_pin_untrack_xact(pin: &SiftF2PartPin) {
    unsafe {
        let p = pin.as_ptr().cast::<CSiftF2PartPin>();
        if core::mem::take(&mut (*p).on_xact_list) {
            XACT_PINS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub(crate) unsafe extern "C" fn sift_r3_pin_gone_cb(arg: *mut c_void) {
    let pin = arg.cast::<CSiftF2PartPin>();
    unsafe {
        sift_f2_pin_untrack_xact(&*arg.cast());
        dlist::for_each(&raw const (*pin).holds as *const dlist_head, |node| {
            pin_slot_detach(&mut *node.byte_sub(offset_of!(CGbufPinSlot, node)).cast());
        });
    }
}
pub(crate) unsafe extern "C" fn sift_r3_gbuf_gone_cb(arg: *mut c_void) {
    unsafe {
        sift_f2_gbuf_untrack_xact(&*arg.cast());
        let gb = &mut *arg.cast::<GbufFull>();
        gb.pin_slot.release();
    }
}
/* ---- Rust-only gbuf_ffi hooks ---- */
pub unsafe fn with_pin_cache<R>(use_cache: impl FnOnce(&HostMemCtx) -> Result<R, SiftError>) -> Result<R, SiftError> {
    let mut r = ColumnProjection::default();
    unsafe { r.buffer_result()? };
    use_cache(unsafe { &*r.relation.cast() })
}

pub unsafe fn sift_r3_gb_pin_build_try<'a>(
    rel: &'a HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    d: &CPartDesc,
    part_id: u32,
) -> Result<(&'a CSiftF2PartPin, u32, u32), SiftError> {
    unsafe {
        let old = sift_r3_mcxt_current();
        let cx = stor_mcxt_create(old.as_ref(), c"sift cache f2 part pin", 2)?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let build = (|| -> Result<*mut CSiftF2PartPin, SiftError> {
            let pin_ptr =
                stor_mcxt_alloc_zero(cx.as_ref(), size_of::<CSiftF2PartPin>())?.into_raw().cast::<CSiftF2PartPin>();
            let pin = &mut *pin_ptr;
            pin.locator = rel.locator();
            pin.part_gen = d.part_gen;
            pin.part_id = part_id;
            pin.cx = cx;
            Reset::Pin(pin).register()?;
            let mut vr = ColumnProjection {
                index: core::ptr::from_ref(store).cast_mut().cast(),
                predicate: core::ptr::from_ref(d).cast_mut().cast(),
                oid: part_id,
                kind: 9,
                mode: 0,
                relation: rel.as_ptr().cast(),
                ..Default::default()
            };
            vr.buffer_result()?;
            let part = vr.predicate.cast::<CSiftPart>();
            (*part).pin = pin_ptr;
            let mut gr =
                WriteDeletes { kind: 12, relation: rel.as_ptr().cast(), snapshot: part.cast(), ..Default::default() };
            gr.delete_result()?;
            let gdir = gr.snapshot.cast::<CGranuleDesc>();
            let directory = sift_pg_base::guard::opt_slice(gdir, part_ngranules(&*part) as usize);
            pin.set_part(&mut *part, directory)?;
            if !store.host.is_null() && (*store.host).build_col_map.is_some() {
                let mut cmr = PartitionTier {
                    partition: core::ptr::from_ref(store).cast_mut().cast(),
                    data: part.cast(),
                    target: cx.cast(),
                    kind: 3,
                    mode: 0,
                    relation: rel.as_ptr().cast(),
                    ..Default::default()
                };
                cmr.partition_result()?;
                pin.col_map = core::ptr::with_exposed_provenance_mut(cmr.value as usize);
            }
            let mut tmin = u64::MAX;
            let mut tmax = 0u64;
            for gd in directory {
                tmin = tmin.min(gd.tid_min);
                tmax = tmax.max(gd.tid_max);
            }
            pin.tid_min = tmin;
            pin.tid_max = tmax;
            pin.desc.set(*d);
            pin.dv_blk.set(INVALID_BLOCK_NUMBER);
            Ok(pin_ptr)
        })();
        drop(_mcxt);
        let pin = build?;
        Ok((&*pin, rel.oid(), sift_pg_base::pg::externs::sift_f2_rel_hash(rel.as_ptr())))
    }
}
pub fn sift_r3_gb_stats_pin(hit: bool) {
    let mut r =
        StoreLayout { kind: 8, mode: 11, result_code: SIFT_CACHE_CLS_PIN, count: i32::from(hit), ..Default::default() };
    unsafe { r.inspect() };
}

pub unsafe fn sift_r3_gb_single_row_init_try(
    rel: &HostRel,
    part_id: u32,
    l0_head: u32,
    tid: u64,
    ncols: u16,
) -> Result<(&mut sift_pg_table::types::CSiftF2GranuleBuf, sift_pg_base::pg::PgMcxtGuard), SiftError> {
    unsafe {
        let top = xact::top_context();
        let pin_cx =
            stor_mcxt_create(top.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift cache f2 part pin", 2)?.into_raw();
        let pin_ptr =
            stor_mcxt_alloc_zero(pin_cx.as_ref(), size_of::<CSiftF2PartPin>())?.into_raw().cast::<CSiftF2PartPin>();
        let cx = stor_mcxt_create(top.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift f2 granule", 0)?.into_raw();
        let gb_ptr = stor_mcxt_alloc_zero(cx.as_ref(), size_of::<GbufFull>())?.into_raw().cast::<GbufFull>();
        let (pin, gb) = (&mut *pin_ptr, &mut *gb_ptr);
        pin.locator = rel.locator();
        pin.part_id = part_id;
        pin.refcnt.set(1);
        pin.ext_holds = 1;
        pin.uncached.set(true);
        pin.lru_tick.set((crate::host::bindings().crt.sift_cache_tick)());
        pin.cx = pin_cx;
        Reset::Pin(pin).register()?;
        let desc = pin.desc.get_mut();
        desc.header_blk = l0_head;
        desc.ext_flags = SIFT_PART_EXT_SLAB;
        desc.dv_blk = INVALID_BLOCK_NUMBER;
        pin.dv_blk.set(INVALID_BLOCK_NUMBER);
        pin.dv_current.set(true);
        pin.tid_min = tid;
        pin.tid_max = tid;
        gb.refcnt = 1;
        gb.cx = cx;
        gb.attach(&*pin_ptr.cast());
        Reset::Buffer(gb).register()?;
        gb.gid = 0;
        gb.nrows = 1;
        gb.ncols = ncols;
        Ok((&mut *gb_ptr.cast(), sift_pg_base::pg::PgMcxtGuard::switch(cx)))
    }
}
pub fn sift_r3_gb_count_dv_full_load() {
    let mut r = StoreLayout { kind: 6, mode: 6, ..Default::default() };
    unsafe { r.inspect() };
}
pub fn sift_r3_gb_count_dv_v2_neg_hit() {
    let mut r = StoreLayout { kind: 6, mode: 6, result_code: 1, ..Default::default() };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_gb_patch_try(gb: &sift_pg_table::types::CSiftF2GranuleBuf, phys: c_int) -> Result<(), SiftError> {
    let Some(patch) = gb.patch else { return Ok(()) };
    let mut r = ColumnProjection {
        index: core::ptr::from_ref(gb).cast_mut().cast(),
        kind: 1,
        mode: phys,
        relation: patch as *mut _,
        ..Default::default()
    };
    unsafe { r.buffer_result() }
}
pub unsafe fn sift_r3_gb_lru_hold(hold: &sift_abi::handles::SiftLruHold) {
    let mut r = StoreLayout { kind: 8, mode: 13, store: hold.as_ptr().cast(), ..Default::default() };
    unsafe { r.inspect() };
}
/* ---- Direct C-ABI granule buffer loaders (replaces gbuf_make + sift_f2_gbuf_load*) ---- */

unsafe fn gbuf_make_inner<'a>(
    rel: &'a HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    handle: &SiftF2PartPin,
    g: u32,
    parent: Option<&sift_abi::HostMemCtx>,
    lazy: bool,
    load_chunks: bool,
) -> Result<&'a mut GbufFull, SiftError> {
    unsafe {
        let name = if lazy { c"sift cache f2 granule" } else { c"sift f2 granule" };
        let cx = stor_mcxt_create(parent, name, 1)?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let res = (|| -> Result<&'a mut GbufFull, SiftError> {
            let gb_ptr = stor_mcxt_alloc_zero(cx.as_ref(), size_of::<GbufFull>())?.into_raw().cast::<GbufFull>();
            let gb = &mut *gb_ptr;
            gb.refcnt = 1;
            gb.cx = cx;
            gb.store = store.map_or(ptr::null_mut(), |s| core::ptr::from_ref(s).cast_mut().cast());
            gb.attach(handle);
            let pin = &mut *handle.as_ptr().cast::<CSiftF2PartPin>();
            if !lazy {
                sift_f2_pin_mark_scan(pin);
            }
            pin.refcnt.set(pin.refcnt.get() + 1);
            pin.ext_holds += 1;
            Reset::Buffer(gb).register()?;
            gb.gid = g;
            let part = pin.part_ptr();
            let gdir = pin.granules();
            if lazy {
                let lg_ptr =
                    stor_mcxt_alloc_zero(cx.as_ref(), size_of::<CLazyGranule>())?.into_raw().cast::<CLazyGranule>();
                gb.lazy = lg_ptr;
                sift_r3_lazy_granule_open_desc(
                    sift_pg_col::host::types::PartReader::borrow(rel, part)?,
                    g,
                    &gdir[g as usize],
                    &mut *lg_ptr,
                )?;
                let lg = &*lg_ptr;
                let gd = lg.gd;
                gb.gdesc = gd;
                gb.rec = lg.rec;
                gb.view = sift_rs_granule_open_part(
                    sift_pg_col::host::types::PartReader::borrow(rel, part)?,
                    sift_pg_base::guard::opt_slice(lg.rec.cast::<u8>(), gd.data_len as usize),
                    Some(&gb.gdesc),
                )?;
            } else {
                gb.gdesc = gdir[g as usize];
                sift_f2_gbuf_init_sliced(rel, &mut *gb_ptr.cast(), load_chunks)?;
            }
            let gdesc = gb.gdesc;
            let ncols = part_ncols(&*part);
            let all_frozen = (gdesc.flags & SIFT_GDESC_ALL_FROZEN) != 0;
            let single_xact = (gdesc.flags & SIFT_GDESC_SINGLE_XACT) != 0;
            gb.nrows = gdesc.nrows;
            gb.ncols = ncols;
            gb.single_xact = single_xact;
            if single_xact {
                gb.sxmin = gdesc.min_xid as u32;
                gb.scmin = gdesc.single_cmin;
            } else if !all_frozen {
                let vers = sift_r3_part_read_vers(sift_pg_col::host::types::PartReader::borrow(rel, part)?, gdir, g)?;
                gb.vers = vers.map_or(ptr::null_mut(), |rows| rows.into_raw().cast());
            }
            gb.all_frozen = all_frozen || (!single_xact && gb.vers.is_null());
            let nc = usize::from(ncols);
            gb.col_dec = stor_mcxt_alloc_zero(cx.as_ref(), nc)?.into_raw().cast();
            gb.col_i = stor_mcxt_alloc_zero(cx.as_ref(), nc * size_of::<*mut i64>())?.into_raw().cast();
            gb.col_f = stor_mcxt_alloc_zero(cx.as_ref(), nc * size_of::<*mut f64>())?.into_raw().cast();
            gb.col_s = stor_mcxt_alloc_zero(cx.as_ref(), nc * size_of::<*mut CStrCell>())?.into_raw().cast();
            gb.col_tag = stor_mcxt_alloc_zero(cx.as_ref(), nc * size_of::<*mut u8>())?.into_raw().cast();
            gb.col_isnull = stor_mcxt_alloc_zero(cx.as_ref(), nc * size_of::<*mut bool>())?.into_raw().cast();
            if sift_pg_base::pg::mem::context_ptr(parent) == xact::top_context().cast() {
                sift_f2_gbuf_track_xact(&*gb_ptr.cast());
            }
            Ok(gb)
        })();
        drop(_mcxt);
        res
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_load(
    rel: &HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: &SiftF2PartPin,
    g: u32,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        sift_f2_pin_mark_scan(&*pin.as_ptr().cast());
        let top = xact::top_context();
        pg_rs_call_result(Some(rel), ptr::null_mut(), || {
            gbuf_make_inner(rel, store.as_ref(), pin, g, top.cast::<HostMemCtx>().as_ref(), false, true)
                .map(|p| ptr::from_mut(p).cast())
        })
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_open_sliced(
    rel: &HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: &SiftF2PartPin,
    g: u32,
    parent: *mut HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        sift_f2_pin_mark_scan(&*pin.as_ptr().cast());
        let p = if parent.is_null() { xact::top_context().cast() } else { parent };
        pg_rs_call_result(Some(rel), ptr::null_mut(), || {
            gbuf_make_inner(rel, store.as_ref(), pin, g, p.as_ref(), false, false).map(|gb| ptr::from_mut(gb).cast())
        })
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_load_lazy(
    rel: *mut HostRel,
    _store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut SiftF2PartPin,
    g: u32,
    parent: *mut HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        let gb = pg_rs_call_result(rel.as_ref(), ptr::null_mut(), || {
            let rel = sift_pg_base::view::require_ref(rel, "relation")?;
            let pin = sift_pg_base::view::require_ref(pin, "part pin")?;
            let gb = gbuf_make_inner(rel, None, pin, g, parent.as_ref(), true, false)?;
            sift_r3_lazy_granule_load(rel, &mut *(*gb).lazy, &[SIFT_COL_TID_IDX])?;
            sift_r3_gbuf_tids(&*ptr::from_mut(gb).cast())?;
            Ok(ptr::from_mut(gb))
        });
        gb.cast()
    }
}
