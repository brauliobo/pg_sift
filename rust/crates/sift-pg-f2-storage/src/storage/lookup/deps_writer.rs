use crate::c::sift_host_free;
use crate::f2::storage::abi::{DerivedStrHdr, SEC_LOOKUP_DEPS};
use crate::f2::storage::common::{host_alloc_bytes, host_free_ptr};
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::l0::rdep::{
    SiftRdepBuilder, sift_rdep_add_composite, sift_rdep_add_hash, sift_rdep_add_i64, sift_rdep_builder_finish,
};
use crate::f2::storage::lookup::raw_map::CDerivedListHdr;
use crate::guard::{opt_slice, opt_slice_mut};
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{SiftDerivedGranDeps, SiftDerivedListPart, SiftGranDepsBuf, counted_refs, sift_format_version};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::lookup::{
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF, make_lookup_spec,
};
use sift_f2_derived::rdep::{
    SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};
use sift_f2_part::lookup::deps_writer::{DepsFinishPlan, DepsWriterEngine, GranDepsSummary, SlotAppendData};
use sift_f2_wire::lookup_deps::{DepRefs, LookupDepsSlot};
const VARINT_PUT_VISIT: c_int = 35;
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupDepsWriter {
    own: *mut sift_abi::handles::SiftRsOwned,
    n_out: u16,
    spool: *mut c_void,
    spool_pos: u64,
    rs: *mut DepsWriterEngine,
}
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind, sift_spool_seek,
    sift_spool_write,
};
fn visit_varint_puts(w: &mut DepsWriterEngine) {
    for _ in 0..w.take_varint_puts() {
        (crate::host::bindings().preagg.f2c_phase_visit)(VARINT_PUT_VISIT);
    }
}
unsafe fn spool_write_vec(spool: *mut c_void, bytes: Vec<u8>) {
    unsafe {
        if bytes.is_empty() {
            return;
        }
        let len = bytes.len();
        let tmp = host_alloc_bytes(len, false);
        if tmp.is_null() {
            return;
        }
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), tmp, len);
        drop(bytes);
        sift_spool_write(spool.cast(), tmp.cast(), len);
        host_free_ptr(tmp);
    }
}
fn emit_slot_append(
    w: &mut SiftLookupDepsWriter,
    rdep: Option<&mut SiftRdepBuilder>,
    spec64: u64,
    dst_g: u32,
    app: SlotAppendData,
) {
    let SlotAppendData { spool_bytes, rdep_fks, rdep_maps } = app;
    if let Some(rdep) = rdep {
        unsafe {
            for &fk in &rdep_fks {
                sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fk, dst_g);
            }
            for &mh in &rdep_maps {
                sift_rdep_add_hash(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh, dst_g);
            }
        }
    }
    drop(rdep_fks);
    drop(rdep_maps);
    unsafe { spool_write_vec(w.spool, spool_bytes) };
}

/// Looks up the routes of a granule's lookup rows again. False when a row is damaged.
unsafe fn deps_replay_refs(
    refs: DepRefs<'_>,
    spec64: u64,
    cache: *mut sift_abi::HostLookupCache,
    spec_sig: u32,
    mut rdep: Option<&mut SiftRdepBuilder>,
    dst_slot: u32,
    gbuf: &mut SiftGranDepsBuf,
) -> bool {
    (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_DEPS_REPLAY_REFS);
    for r in counted_refs(refs) {
        let Ok(r) = r else { return false };
        let mut attr: *const DerivedStrHdr = ptr::null();
        unsafe {
            (crate::host::bindings().preagg.sift_gran_deps_add_fk)(gbuf, r.fk);
            if let Some(rd) = rdep.as_deref_mut() {
                sift_rdep_add_i64(rd, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, r.fk, dst_slot);
            }
            if cache.is_null()
                || !(crate::host::bindings().preagg.sift_derived_cache_entity)(cache, r.fk, (&raw mut attr).cast())
                || attr.is_null()
            {
                continue;
            }
            let (attr_data, attr_len) = (attr.add(1).cast::<c_char>(), (*attr).len);
            let [(k0, kl0), (k1, kl1)] =
                r.keys.map(|key| key.map_or((ptr::null(), 0), |k| (k.as_ptr().cast::<c_char>(), k.len() as u32)));
            let mh =
                (crate::host::bindings().preagg.sift_map_key_hash)(spec_sig, attr_data, attr_len, k0, kl0, k1, kl1);
            (crate::host::bindings().preagg.sift_gran_deps_add_map)(gbuf, mh as i64);
            if let Some(rdep) = rdep.as_deref_mut() {
                let domain = SIFT_RDEP_DOMAIN_LOOKUP_MAP;
                sift_rdep_add_composite(rdep, domain, spec64, mh, attr_data, attr_len, k0, kl0, k1, kl1, dst_slot);
            }
        }
    }
    true
}
pub unsafe extern "C" fn sift_deps_writer_begin(
    ng: u32,
    h: *const CDerivedListHdr,
    mem_budget: u64,
) -> *mut SiftLookupDepsWriter {
    unsafe {
        let w = host_alloc_bytes(size_of::<SiftLookupDepsWriter>(), true).cast::<SiftLookupDepsWriter>();
        let mem_cap = (2u64 << 20).min((mem_budget / 4).max((BLCKSZ as u64) * 8));
        let hr = &*h;
        let spec = make_lookup_spec(hr.lk_attr_attnum, hr.lk_key_attnum[0], hr.lk_key_attnum[1]);
        (*w).n_out = hr.n_out;
        (*w).spool = (sift_spool_budget(mem_cap as usize)).cast();
        let pooled = sift_format_version >= c_int::from(SIFT_F2_FMT_2_4);
        let Ok((rs, own)) = sift_pg_base::pg::mcxt::pg_own_box(
            (crate::host::bindings().preagg.sift_f2c_current_mem_ctx)(),
            DepsWriterEngine::new(ng, hr.n_out, pooled, spec, PG_MAX_ALLOC_SIZE as u64),
        ) else {
            return ptr::null_mut();
        };
        (*w).rs = rs;
        (*w).own = own;
        w
    }
}
pub(crate) fn sift_deps_writer_max_bytes(w: Option<&SiftLookupDepsWriter>) -> u64 {
    w.and_then(|w| unsafe { w.rs.as_ref() }).map_or(0, |rs| rs.max_bytes)
}
pub(crate) fn sift_deps_writer_used_bytes(w: Option<&SiftLookupDepsWriter>) -> u64 {
    let Some(w) = w else {
        return 0;
    };
    let Some(rs) = (unsafe { w.rs.as_ref() }) else {
        return 0;
    };
    if w.spool.is_null() {
        return 0;
    }
    let sp_len = unsafe { sift_spool_len(w.spool.cast()) };
    rs.used_bytes(sp_len)
}
pub(crate) fn sift_deps_writer_mark_candidate(w: Option<&mut SiftLookupDepsWriter>, g: u32) {
    if let Some(rs) = w.and_then(|w| unsafe { w.rs.as_mut() }) {
        rs.mark_candidate(g);
    }
}

unsafe fn add_granule(
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: &SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs: DepRefs<'_>,
) {
    (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_DEPS_ENCODE_REFS);
    unsafe {
        let Some(writer) = w.as_ref() else { return };
        let (spool, Some(eng)) = (writer.spool, writer.rs.as_mut()) else { return };
        let head = GranDepsSummary {
            fk_min: gd.fk_min,
            fk_max: gd.fk_max,
            fk_bloom: gd.fk_bloom,
            map_bloom: gd.map_bloom,
            n_fks: gd.n_fks,
            n_maps: gd.n_maps,
        };
        let (fks, maps) = (opt_slice(fks, gd.n_fks as usize), opt_slice(maps, gd.n_maps as usize));
        let bytes = eng.add_granule(g, sift_spool_len(spool.cast()), head, fks, maps, refs);
        visit_varint_puts(eng);
        spool_write_vec(spool, bytes);
    }
}
/// `refs` is what `LookupRefs` collected of the granule, with the strings in place.
pub unsafe extern "C" fn sift_deps_writer_add(
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: &SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs: *const c_char,
    refs_len: u32,
) {
    unsafe {
        let refs = opt_slice(refs.cast::<u8>(), refs_len as usize);
        let n_out = w.as_ref().map_or(1, |writer| writer.n_out);
        add_granule(w, g, gd, fks, maps, DepRefs::new(refs, None, n_out));
    }
}
#[derive(Debug)]
pub struct SiftDepsWriterCopySlotArgs {
    pub w: *mut SiftLookupDepsWriter,
    pub dst_g: u32,
    pub src: *const SiftDerivedListPart,
    pub src_g: u32,
    pub cache: *mut sift_abi::HostLookupCache,
    pub spec_sig: u32,
    pub rdep: *mut SiftRdepBuilder,
    pub recompute_routes: bool,
}
pub unsafe fn sift_deps_writer_copy_slot(
    SiftDepsWriterCopySlotArgs {
        w,
        dst_g,
        src,
        src_g,
        cache,
        spec_sig,
        rdep,
        recompute_routes,
    }: SiftDepsWriterCopySlotArgs,
) -> bool {
    unsafe {
        (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_DEPS_COPY_SLOT);
        if w.is_null() {
            return true;
        }
        let (spool, rs) = ((*w).spool, (*w).rs);
        if rs.is_null() {
            return true;
        }
        let list = &*src;
        if !(crate::host::bindings().preagg.sift_derived_list_granule_dependent)(list, src_g) {
            (*rs).mark_bypass(dst_g);
            return true;
        }
        let (n_out, spec64, want_rdep) = (list.hdr.n_out, list.lookup_spec(), !rdep.is_null());
        let sp_len = sift_spool_len(spool.cast());
        let (refs, copied) = if let Some(section) = list.granule_section() {
            let Ok(deps) = section.granule(src_g) else {
                (*rs).mark_candidate(dst_g);
                return true;
            };
            let refs = deps.refs(n_out);
            let copied = (!recompute_routes && has_plain_keys(deps.slot())).then(|| {
                (*rs).copy_v2_slot(dst_g, sp_len, *deps.slot(), deps.section_bytes(), refs.clone(), want_rdep)
            });
            (refs, copied)
        } else {
            let list_deps = list.list_deps();
            let Some((summary, refs)) =
                list_deps.granule(src_g).and_then(|deps| Some((deps.summary?, deps.refs(n_out))))
            else {
                (*rs).mark_candidate(dst_g);
                return true;
            };
            let copied = (!recompute_routes && !refs.bytes().is_empty())
                .then(|| (*rs).copy_v1_slot(dst_g, sp_len, &summary, refs.clone(), want_rdep));
            (refs, copied)
        };
        if let Some(app) = copied {
            visit_varint_puts(&mut *rs);
            emit_slot_append(&mut *w, rdep.as_mut(), spec64, dst_g, app);
            return true;
        }
        if refs.bytes().is_empty() {
            (*rs).mark_candidate(dst_g);
            return true;
        }
        let mut gbuf = SiftGranDepsBuf {
            fks: ptr::null_mut(),
            n_fks: 0,
            cap_fks: 0,
            maps: ptr::null_mut(),
            n_maps: 0,
            cap_maps: 0,
        };
        let mut deps_hdr = SiftDerivedGranDeps::default();
        if deps_replay_refs(refs.clone(), spec64, cache, spec_sig, rdep.as_mut(), dst_g, &mut gbuf) {
            let _ = (crate::host::bindings().preagg.sift_gran_deps_finish)(&mut gbuf, &mut deps_hdr);
            add_granule(w, dst_g, &deps_hdr, gbuf.fks, gbuf.maps, refs);
        } else {
            (*rs).mark_candidate(dst_g);
        }
        sift_pg_base::guard::free_opt(gbuf.fks);
        sift_pg_base::guard::free_opt(gbuf.maps);
        true
    }
}
/// Whether the writer can take the keys of a slot without looking them up again.
const fn has_plain_keys(slot: &LookupDepsSlot) -> bool {
    matches!(slot.fk_codec, SIFT_LDEP_CODEC_NONE | SIFT_LDEP_CODEC_FIXED64 | SIFT_LDEP_CODEC_PACKED_OFF)
        && matches!(slot.map_codec, SIFT_LDEP_CODEC_NONE | SIFT_LDEP_CODEC_FIXED64)
}
unsafe extern "C" fn deps_writer_fill(arg: *mut c_void, off: u64, n: u64, out: *mut c_char) {
    unsafe {
        let w = &mut *arg.cast::<SiftLookupDepsWriter>();
        let (written, sp_off, rem) = {
            let eng = &*w.rs;
            let dst = opt_slice_mut(out.cast::<u8>(), n as usize);
            eng.fill_prefix(off, dst)
        };
        if rem > 0 {
            if sp_off != w.spool_pos {
                sift_spool_seek(&mut *w.spool.cast(), sp_off);
            }
            sift_spool_read(w.spool.cast(), out.add(written).cast(), rem);
            w.spool_pos = sp_off + (rem as u64);
        }
    }
}
pub unsafe extern "C" fn sift_deps_writer_finish(
    w: *mut SiftLookupDepsWriter,
    ng: u32,
    rdep: *mut SiftRdepBuilder,
    sec_out: *mut CSecInput,
    has_refs_out: *mut bool,
) {
    unsafe {
        (crate::host::bindings().preagg.f2c_phase_visit)(crate::f2::consts::F2C_PV_DEPS_SEC_SERIALIZE);
        sec_out.write(CSecInput::default());
        if !has_refs_out.is_null() {
            has_refs_out.write(false);
        }
        if w.is_null() || ng == 0 {
            return;
        }
        let (spool, rs) = ((*w).spool, (*w).rs);
        if rs.is_null() {
            return;
        }
        let sp_len = sift_spool_len(spool.cast());
        let (pool_wire, cands) = {
            let eng = &mut *rs;
            (eng.take_pool_wire(ng, sp_len), eng.candidate_granules(ng))
        };
        if !rdep.is_null() {
            for &cg in &cands {
                sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, 0, 0, cg);
            }
        }
        drop(cands);
        spool_write_vec(spool, pool_wire);
        {
            let data_bytes = sift_spool_len(spool.cast());
            let mut rdep_len = 0u64;
            let rdep_buf = if !rdep.is_null() {
                let p = sift_rdep_builder_finish(rdep, ng, &mut rdep_len);
                if !p.is_null() {
                    #[cfg(feature = "testing")]
                    {
                        sift_preagg_refresh_stats.rdep_parts_written += 1;
                    }
                }
                p
            } else {
                ptr::null_mut()
            };
            let plan = pg_global::result_out(DepsFinishPlan::default(), |plan| {
                *plan = (*rs).finalize(ng, data_bytes, rdep_len)?;
                Ok(())
            });
            if !rdep_buf.is_null() {
                use crate::f2::consts::ZEROS;
                if plan.rdep_pad > 0 {
                    sift_spool_write(spool.cast(), ZEROS.as_ptr().cast(), plan.rdep_pad);
                }
                sift_spool_write(spool.cast(), rdep_buf.cast(), rdep_len as usize);
                sift_host_free(rdep_buf);
            }
            sift_spool_rewind(spool.cast());
            (*w).spool_pos = 0;
            if plan.total_len <= (4u64 << 20) {
                let buf = host_alloc_bytes(plan.total_len as usize, false);
                deps_writer_fill(w.cast(), 0, plan.total_len, buf.cast());
                sift_deps_writer_close(w);
                sec_out.write(CSecInput {
                    tag: SEC_LOOKUP_DEPS,
                    data: buf.cast(),
                    len: plan.total_len,
                    ..CSecInput::default()
                });
            } else {
                sec_out.write(CSecInput {
                    tag: SEC_LOOKUP_DEPS,
                    len: plan.total_len,
                    fill: Some(deps_writer_fill),
                    fill_arg: w.cast(),
                    ..CSecInput::default()
                });
            }
            if !has_refs_out.is_null() {
                has_refs_out.write(plan.any_refs);
            }
        }
    }
}
pub unsafe fn sift_deps_writer_has_rdep(w: *const SiftLookupDepsWriter) -> bool {
    unsafe {
        if w.is_null() {
            return false;
        }
        let rs = (*w).rs;
        if rs.is_null() { false } else { (*rs).has_rdep }
    }
}
pub unsafe fn sift_deps_writer_close(w: *mut SiftLookupDepsWriter) {
    unsafe {
        if w.is_null() {
            return;
        }
        let wr = &mut *w;
        if !wr.own.is_null() {
            let own = wr.own;
            wr.own = ptr::null_mut();
            wr.rs = ptr::null_mut();
            crate::pg::externs::sift_rs_owned_drop(own);
        }
        if !wr.spool.is_null() {
            let sp = wr.spool;
            wr.spool = ptr::null_mut();
            sift_spool_close(sp.cast());
        }
    }
}
