use crate::f2::preagg::derived_host_plan::CPlanSnapshot;
use crate::f2::preagg::views::PlanSnapshotView;
use crate::preagg::pdl::preagg::*;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::guard;
use sift_pg_f2_storage::storage::l0::delvec_wire::DvHeader;
pub fn sift_f2c_current_mem_ctx() -> *mut sift_abi::HostMemCtx {
    sift_pdl_current_context()
}
pub(crate) fn sift_f2c_limit_preagg_dims() -> c_int {
    sift_pdl_max_dims()
}
pub(crate) fn sift_f2c_limit_preagg_meas() -> c_int {
    sift_pdl_max_measures()
}
pub(crate) fn sift_f2c_limit_preagg_rleaves() -> c_int {
    sift_pdl_max_leaves()
}
pub fn sift_f2c_limit_preagg_off_max() -> u64 {
    sift_pdl_max_offset()
}
pub(crate) unsafe fn sift_preagg_family_predicate_hash(predicate: *const sift_abi::PgList) -> u64 {
    if predicate.is_null() {
        return 0;
    }
    pg_call_val(|| {
        let a = sift_pdl_pg_node_to_string(predicate.cast())?;
        let sp = a;
        let bytes = unsafe { sift_pg_base::cstr::cstr_bytes(sp) };
        let mut h = fmix64((bytes.len() as u64) + 1);
        for &b in bytes {
            h = fold64(h, u64::from(b));
        }
        pfree_pg(sp.cast())?;
        Ok(fmix64(h) | 1)
    })
}
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_check_interrupts as sift_host_preagg_check_interrupts;
pub(crate) unsafe fn sift_host_preagg_fail_corrupt(msg: *const c_char) -> ! {
    pg_call(|| sift_pdl_pg_fail_corrupt(msg.cast()));
    sift_pg_base::guard::diverge_abort("sift_host_preagg_fail_corrupt")
}
#[cfg(feature = "testing")]
pub(crate) fn sift_host_preagg_set_cancel_pending() {
    sift_pdl_cancel();
}
pub(crate) fn sift_host_preagg_mem_commit(batch: *mut c_void, charge: u64) {
    pg_call(|| sift_pdl_pg_commit_memory(batch, charge));
}
pub(crate) use crate::f2::preagg::pdl::derived_run::sift_host_derived_index_has_lookup as sift_host_preagg_index_has_lookup;
pub(crate) fn sift_host_preagg_is_parallel_worker() -> bool {
    sift_pdl_parallel_worker() != 0
}
pub unsafe fn sift_r3_chunk_ctx(p: *const c_void) -> *mut c_void {
    sift_pdl_chunk_context(p).cast()
}
pub use sift_pg_base::pg::mcxt_switch as sift_r3_memctx_switch;
pub unsafe fn sift_r3_memctx_delete(cx: *mut sift_abi::HostMemCtx) {
    pg_call(|| mcxt_delete(cx));
}
pub(crate) fn sift_host_f25_write_allowed() -> bool {
    pg_call_val(|| {
        let a = sift_pdl_pg_f25_write_allowed();
        Ok(a != 0)
    })
}
pub(crate) fn sift_host_stat_add(kind: c_int, n: i64) {
    pg_call(|| sift_pdl_pg_stat_add(i64::from(kind), n));
}
pub(crate) unsafe fn sift_preagg_host_pending_rows(o: *const c_void, rows: *mut u16, cap: u16) -> u16 {
    pg_call_val(|| {
        let a = sift_pdl_pg_cdi_gran_remaps(o.cast_mut(), rows.cast(), u64::from(cap))?;
        Ok(a as u16)
    })
}
pub(crate) unsafe fn sift_preagg_host_unseen_rows(o: *const c_void, unseen: *mut u16, cap: u16) -> c_int {
    pg_call_val(|| {
        let a = sift_pdl_pg_vis_inserted(o.cast_mut(), unseen.cast(), u64::from(cap))?;
        Ok(a as i32)
    })
}
pub(crate) fn sift_preagg_host_pending_mask_visit() {
    f2c_phase_visit(169);
}
/// Reads what a snapshot shows of the changed columns in `att_bloom` of a part, or returns null if nothing changed.
pub(crate) fn load_column_deltas(
    base: &HostRel,
    snapshot: Option<&CPlanSnapshot>,
    part_id: u32,
    part_gen: u64,
    ngranules: u32,
    att_bloom: u64,
) -> Result<*mut c_void, SiftError> {
    f2c_phase_visit(170);
    let Some(view) = snapshot.map(PlanSnapshotView::new).filter(|_| att_bloom != 0) else {
        return Ok(ptr::null_mut());
    };
    let mut parts = view.partitions().iter().zip(view.tails());
    let Some((entry, tail)) = parts.find(|(entry, _)| entry.part_id as u32 == part_id).filter(|p| p.1.has_col_delta)
    else {
        return Ok(ptr::null_mut());
    };
    let snap = guard(|| crate::host::sift_vacuum_maint_snap(true))?;
    if snap.is_null() {
        return Ok(ptr::null_mut());
    }
    let (entry, tail) = (ptr::from_ref(entry).cast_mut().cast(), ptr::from_ref(tail).cast_mut().cast());
    let (ngranules, version) = (u64::from(ngranules), view.raw().manifest_version);
    sift_pdl_pg_tbl_f2_vis_begin(base.as_ptr(), entry, tail, snap, part_gen, att_bloom, ngranules, version)
}
pub(crate) unsafe fn sift_host_preagg_cd_prior_granule(
    base: *mut u8,
    entry: *const c_void,
    tail: *const crate::f2::preagg::derived_host_plan::CPartTailView,
    version: u64,
    part_gen: u64,
    ngranules: u32,
    g: u32,
    snap: Option<&sift_abi::HostSnap>,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const sift_abi::handles::SiftF2Store,
    applied: sift_f2_preagg::cd_stamp::CdDigest,
) -> *mut c_void {
    pg_call_val(|| {
        if applied.delta_cut == 0 || entry.is_null() || tail.is_null() || snap.is_none() || att_bloom == 0 {
            return Ok(ptr::null_mut());
        }
        let has_cd = unsafe { (*tail).has_col_delta };
        if !has_cd {
            return Ok(ptr::null_mut());
        }
        let a = sift_pdl_pg_col_delta_read_captured_chain(
            base.cast(),
            entry.cast_mut(),
            tail.cast(),
            snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            inputs.cast_mut(),
            store.cast(),
            (&raw const applied).cast(),
            part_gen,
            att_bloom,
            version,
            u64::from(ngranules),
            u64::from(g),
        )?;
        Ok(a)
    })
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CPdlDvHeaderData {
    magic: u32,
    version: u16,
    flags: u16,
    crc32c: u32,
    ngranules: u32,
    part_gen: u64,
    dv_gen: u64,
    xid_min: u64,
    xid_max: u64,
    ndead_total: u64,
    ndirty_granules: u32,
    stream_len: u32,
    nextents: u32,
    pad: u32,
}
const _: () = assert!(size_of::<CPdlDvHeaderData>() == 72);
const _: () = assert!(core::mem::offset_of!(CPdlDvHeaderData, ndead_total) == 48);
pub(crate) unsafe fn sift_host_preagg_packed_dv_deser(
    index: &sift_abi::HostRel,
    part: *const CPart,
    hdr: *const CPdlDvHeaderData,
    len: u64,
    rows: u64,
    dir: *const c_void,
) -> *mut CDv {
    pg_call_val(|| {
        let mut grow = unsafe { (*part).hdr().granule_rows };
        if grow < 1 || grow > PDL_GRANULE_ROWS {
            let gr = sift_pdl_pg_f2_granule_rows();
            grow = gr as u32;
        }
        let a = sift_pdl_pg_decode_dv(hdr.cast(), dir.cast_mut(), len, rows, u64::from(grow))?;
        let dv = a.1.cast::<CDv>();
        let pgen = unsafe { (*part).hdr().part_gen };
        if dv.is_null() {
            let why = if a.0.is_null() {
                std::borrow::Cow::Borrowed("")
            } else {
                unsafe { core::ffi::CStr::from_ptr(a.0.cast()) }.to_string_lossy()
            };
            let msg = format!("The packed pre-aggregate has an invalid deletion vector: {why}.\0");
            sift_pdl_pg_seg_corrupt(index.as_ptr().cast(), msg.as_ptr().cast(), pgen)?;
        }
        let mut dead = 0u64;
        let ndirty = unsafe { (*dv).ndirty };
        for i in 0..(ndirty as usize) {
            dead += unsafe { (*(*dv).gran.add(i)).ndead } as u64;
        }
        let ndead_total = unsafe { (*hdr).ndead_total };
        if dead != ndead_total {
            sift_pdl_pg_seg_corrupt(
                index.as_ptr().cast(),
                c"The packed pre-aggregate deletion vector has an inconsistent row count.".as_ptr().cast_mut().cast(),
                pgen,
            )?;
        }
        Ok(dv)
    })
}
/// The stored form of the deletes of a part.
///
/// # Safety
/// The deletes have their granules, and the current context outlives `'a`.
pub(crate) unsafe fn store_deletes<'a>(deletes: &CDv) -> Result<&'a [u8], SiftError> {
    let (data, len) = sift_pdl_pg_serialize_dv(ptr::from_ref(deletes).cast())?;
    // SAFETY: the leaf allocated this many bytes.
    Ok(unsafe { opt_slice(data.cast::<u8>(), len as usize) })
}
/// The stored form of the deletes of some `granules` of a part, which count from the first of them.
///
/// # Safety
/// As for `store_deletes`.
pub(crate) unsafe fn store_granule_deletes<'a>(
    deletes: &CDv,
    granules: &[CSiftGranuleDesc],
) -> Result<&'a [u8], SiftError> {
    let granules = granules.as_ptr().cast_mut().cast();
    let (data, len) = sift_pdl_pg_serialize_dv_chain(ptr::from_ref(deletes).cast(), granules)?;
    // SAFETY: as above.
    Ok(unsafe { opt_slice(data.cast::<u8>(), len as usize) })
}
/// Decodes the deletes of a whole part, or returns `None` if they are not those of `src_gen` up to `src_dv_gen`.
pub(crate) fn read_part_deletes<'a>(
    list: &[u8],
    src_gen: u64,
    src_dv_gen: u64,
    granules: &[CSiftGranuleDesc],
) -> Result<Option<sift_pg_f2_storage::storage::abi::Deletes<'a>>, SiftError> {
    let Ok(header) = DvHeader::decode(list) else {
        return Ok(None);
    };
    let known = header.part_gen == src_gen && (1..=src_dv_gen).contains(&header.dv_gen);
    if !known || header.ngranules as usize != granules.len() || list.len() > u32::MAX as usize {
        return Ok(None);
    }
    let mut rows: Vec<u16> = granules.iter().map(|granule| granule.nrows).collect();
    let (list, len) = (list.as_ptr().cast(), list.len() as u64);
    let raw = sift_pdl_pg_read_dv(list, rows.as_mut_ptr().cast(), len, src_gen, header.dv_gen)?.cast_const().cast();
    // SAFETY: `sift_pdl_pg_read_dv` allocates a valid `CDv` in the current memory context.
    Ok(unsafe { sift_pg_f2_storage::storage::abi::Deletes::from_ptr(raw) })
}
pub(crate) unsafe fn sift_host_preagg_synopsis_allowed(index: Option<&sift_abi::HostRel>) -> bool {
    pg_call_val(|| {
        let a = sift_pdl_pg_f24_cost_synopsis_write_allowed();
        Ok(a != 0 && rel_am(index.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast()) == sift_pdl_preagg_am())
    })
}
pub(crate) unsafe fn sift_host_preagg_kll_open(
    heap: &sift_abi::HostRel,
    indexoid: u32,
    att: i16,
    base_out: *mut *mut c_void,
    index_out: *mut *mut sift_abi::HostRel,
    binding_buf: *mut CDerivedBase,
    leaf_out: *mut c_int,
) -> bool {
    pg_call_val(|| {
        let baseoid = derived_base_oid_rs(heap, indexoid)?;
        if baseoid == 0 {
            return Ok(false);
        }
        let base = if baseoid == rel_oid(heap.as_ptr().cast()) {
            heap.as_ptr()
        } else {
            let b = sift_pdl_pg_try_index_open(u64::from(baseoid), PDL_ACCESS_SHARE_LOCK)?;
            if b.is_null() {
                return Ok(false);
            }
            b.cast()
        };
        let index = sift_pdl_pg_try_index_open(u64::from(indexoid), PDL_ACCESS_SHARE_LOCK)?;
        let mut pred_nonnil = false;
        if !index.is_null() {
            let pr = sift_pdl_pg_relation_get_index_predicate(index)?;
            pred_nonnil = !pr.is_null();
        }
        if index.is_null()
            || rel_indrelid(index.cast()) != rel_oid(heap.as_ptr().cast())
            || (rel_indflags(unsafe { index.cast::<sift_abi::HostRel>().as_ref() }) & 1) == 0
            || derived_kind_rs(rel_am(index.cast())) != PDL_AM_PREAGG
            || pred_nonnil
        {
            if !index.is_null() {
                sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
            }
            if base != heap.as_ptr() {
                sift_pdl_pg_index_close(base.cast(), PDL_ACCESS_SHARE_LOCK)?;
            }
            return Ok(false);
        }
        let bnd = derived_bound_rs(heap, unsafe { &*index.cast::<sift_abi::HostRel>() }, unsafe {
            base.cast::<sift_abi::HostRel>().as_ref()
        })?;
        unsafe { *binding_buf = bnd };
        let leaf = if bnd.rel.is_null() { -1 } else { i32::from(unsafe { *bnd.leaf.add(att as usize) }) };
        if bnd.rel.is_null() || leaf < 0 {
            sift_pdl_pg_index_close(index, PDL_ACCESS_SHARE_LOCK)?;
            if base != heap.as_ptr() {
                sift_pdl_pg_index_close(base.cast(), PDL_ACCESS_SHARE_LOCK)?;
            }
            return Ok(false);
        }
        unsafe {
            *base_out = base.cast();
            *index_out = index.cast();
            *leaf_out = leaf;
        }
        Ok(true)
    })
}
pub(crate) unsafe fn sift_host_preagg_kll_close(
    heap: *mut sift_abi::HostRel,
    base: *mut u8,
    index: *mut sift_abi::HostRel,
    ok: bool,
) {
    pg_call(|| {
        if ok {
            sift_pdl_pg_pgstat_count_index_scan(index.cast())?;
        }
        sift_pdl_pg_index_close(index.cast(), PDL_ACCESS_SHARE_LOCK)?;
        if base != heap.cast() {
            sift_pdl_pg_index_close(base.cast(), PDL_ACCESS_SHARE_LOCK)?;
        }
        Ok(())
    });
}
