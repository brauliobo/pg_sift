use crate::c::sift_host_free;
use crate::f2::consts::SIFT_DERIVED_LIST_DEPS;
use crate::f2::storage::abi::mcxt_register_cb as MemoryContextRegisterResetCallback;
use crate::f2::storage::abi::{DerivedStrHdr, PgMcxtCallback, SEC_LOOKUP_DEPS};
use crate::f2::storage::common::{host_alloc_bytes, host_free_ptr, sift_f2c_current_mem_ctx};
use crate::f2::storage::derived::core::{
    SiftDepsRefIter, SiftDepsRefRec, sift_deps_ref_iter_init, sift_deps_ref_iter_next,
};
use crate::f2::storage::granule::part::write_abi::CSecInput;
use crate::f2::storage::l0::rdep::{
    SiftRdepAddCompositeArgs, SiftRdepBuilder, sift_rdep_add_composite, sift_rdep_add_hash,
    sift_rdep_add_i64, sift_rdep_builder_finish,
};
use crate::f2::storage::lookup::raw_map::CDerivedListHdr;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::host::sift_derived_cache_entity;
#[cfg(feature = "testing")]
use crate::host::sift_preagg_refresh_stats;
use crate::host::{
    SiftDerivedGranDeps, SiftDerivedListPart, SiftGranDepsBuf, SiftLookupDepsSlot, f2c_phase_visit,
    sift_format_version, sift_gran_deps_add_fk, sift_gran_deps_add_map, sift_gran_deps_finish,
    sift_map_key_hash,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_F2_FMT_2_4;
use sift_abi::pg::{BLCKSZ, PG_MAX_ALLOC_SIZE};
use sift_f2_derived::lookup::{
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF,
    SIFT_LDEP_HDR_REFS_POOLED, make_lookup_spec,
};
use sift_f2_derived::rdep::{
    SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};
use sift_f2_part::lookup::deps_writer::{AddGranuleArgs, CopyV2SlotArgs};
use sift_f2_part::lookup::deps_writer::{
    DepsSlot, DepsWriterEngine, GranDepsSummary, SlotAppendData, SrcStringPool,
};
const VARINT_PUT_VISIT: c_int = 35;
#[repr(C)]
#[derive(Debug)]
pub struct SiftLookupDepsWriter {
    cb: PgMcxtCallback,
    n_out: u16,
    spool: *mut c_void,
    spool_pos: u64,
    rs: *mut DepsWriterEngine,
}
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_len, sift_spool_read, sift_spool_rewind,
    sift_spool_seek, sift_spool_write,
};
unsafe extern "C" fn deps_writer_mcxt_reset(arg: *mut c_void) {
    unsafe {
        if arg.is_null() {
            return;
        }
        let w = &mut *arg.cast::<SiftLookupDepsWriter>();
        if !w.rs.is_null() {
            drop(Box::from_raw(w.rs));
            w.rs = ptr::null_mut();
        }
    }
}
fn slot_to_rs(s: &SiftLookupDepsSlot) -> DepsSlot {
    DepsSlot {
        fk_min: s.fk_min,
        fk_max: s.fk_max,
        fk_bloom: s.fk_bloom,
        map_bloom: s.map_bloom,
        nfks: s.nfks,
        nmaps: s.nmaps,
        fk_off: s.fk_off,
        map_off: s.map_off,
        refs_off: s.refs_off,
        refs_len: s.refs_len,
        fk_codec: s.fk_codec,
        map_codec: s.map_codec,
        flags: s.flags,
    }
}
fn visit_varint_puts(w: &mut DepsWriterEngine) {
    for _ in 0..w.take_varint_puts() {
        f2c_phase_visit(VARINT_PUT_VISIT);
    }
}
unsafe fn read_src_pool<'a>(
    src_pooled: bool,
    nstrings: u32,
    offs: *const u32,
    bytes: *const c_char,
) -> SrcStringPool<'a> {
    unsafe {
        if src_pooled && !offs.is_null() {
            let o = opt_slice(offs, (nstrings as usize) + 1);
            let blen = o.last().copied().unwrap_or(0) as usize;
            let b = opt_slice(bytes.cast::<u8>(), blen);
            SrcStringPool {
                nstrings,
                offs: o,
                bytes: b,
            }
        } else {
            SrcStringPool {
                nstrings,
                offs: &[],
                bytes: &[],
            }
        }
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
        ptr::copy_nonoverlapping(bytes.as_ptr(), tmp, len);
        drop(bytes);
        sift_spool_write(spool.cast(), tmp.cast(), len);
        host_free_ptr(tmp);
    }
}
unsafe fn emit_slot_append(
    w: &mut SiftLookupDepsWriter,
    rdep: *mut SiftRdepBuilder,
    spec64: u64,
    dst_g: u32,
    app: SlotAppendData,
) {
    unsafe {
        let SlotAppendData {
            spool_bytes,
            rdep_fks,
            rdep_maps,
        } = app;
        if !rdep.is_null() {
            for &fk in &rdep_fks {
                sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, fk, dst_g);
            }
            for &mh in &rdep_maps {
                sift_rdep_add_hash(rdep, SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh, dst_g);
            }
        }
        drop(rdep_fks);
        drop(rdep_maps);
        let spool = w.spool;
        spool_write_vec(spool, spool_bytes);
    }
}
struct DepsReplayRefsArgs<'a0> {
    src: *const SiftDerivedListPart,
    refs_ptr: *const c_char,
    refs_len: u32,
    cache: *mut sift_abi::HostLookupCache,
    spec_sig: u32,
    rdep: *mut SiftRdepBuilder,
    dst_slot: u32,
    gbuf: &'a0 mut SiftGranDepsBuf,
}
unsafe fn deps_replay_refs(
    DepsReplayRefsArgs {
        src,
        refs_ptr,
        refs_len,
        cache,
        spec_sig,
        rdep,
        dst_slot,
        gbuf,
    }: DepsReplayRefsArgs<'_>,
) -> bool {
    unsafe {
        crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_DEPS_REPLAY_REFS);
        let sr = &*src;
        let pooled =
            !sr.deps_v2_hdr.is_null() && ((*sr.deps_v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
        let spec64 = if !rdep.is_null() {
            make_lookup_spec(
                sr.hdr.lk_attr_attnum,
                sr.hdr.lk_key_attnum[0],
                sr.hdr.lk_key_attnum[1],
            )
        } else {
            0
        };
        let n_out = u16::from_le_bytes([sr.hdr.pad_mid[102], sr.hdr.pad_mid[103]]);
        let mut it = SiftDepsRefIter::default();
        let mut rec = SiftDepsRefRec::default();
        let mut corrupt = false;
        sift_deps_ref_iter_init(
            &raw mut it,
            refs_ptr,
            refs_len,
            pooled,
            n_out,
            sr.deps_pool_nstrings,
            sr.deps_pool_offs,
            sr.deps_pool_bytes,
        );
        while sift_deps_ref_iter_next(&raw mut it, &raw mut rec, &mut corrupt) {
            let r = &rec;
            let mut attr: *const DerivedStrHdr = ptr::null();
            sift_gran_deps_add_fk(gbuf, r.fk);
            if !rdep.is_null() {
                sift_rdep_add_i64(rdep, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, r.fk, dst_slot);
            }
            if !cache.is_null()
                && sift_derived_cache_entity(cache, r.fk, (&raw mut attr).cast())
                && !attr.is_null()
            {
                let attr_len = (*attr).len;
                let attr_data = attr.add(1).cast::<c_char>();
                let kl0 = if r.key[0].is_null() { 0 } else { r.key_len[0] };
                let kl1 = if r.key[1].is_null() { 0 } else { r.key_len[1] };
                let mh =
                    sift_map_key_hash(spec_sig, attr_data, attr_len, r.key[0], kl0, r.key[1], kl1);
                sift_gran_deps_add_map(gbuf, mh as i64);
                if !rdep.is_null() {
                    sift_rdep_add_composite(SiftRdepAddCompositeArgs {
                        b: rdep,
                        domain: SIFT_RDEP_DOMAIN_LOOKUP_MAP,
                        binding_id: spec64,
                        key_hash: mh,
                        p0: attr_data,
                        len0: attr_len,
                        p1: r.key[0],
                        len1: kl0,
                        p2: r.key[1],
                        len2: kl1,
                        slice_id: dst_slot,
                    });
                }
            }
        }
        !corrupt
    }
}
pub unsafe extern "C" fn sift_deps_writer_begin(
    ng: u32,
    h: *const CDerivedListHdr,
    mem_budget: u64,
) -> *mut SiftLookupDepsWriter {
    unsafe {
        let w = host_alloc_bytes(size_of::<SiftLookupDepsWriter>(), true)
            .cast::<SiftLookupDepsWriter>();
        let mem_cap = (2u64 << 20).min((mem_budget / 4).max((BLCKSZ as u64) * 8));
        let hr = &*h;
        let spec = make_lookup_spec(hr.lk_attr_attnum, hr.lk_key_attnum[0], hr.lk_key_attnum[1]);
        (*w).n_out = hr.n_out;
        (*w).spool = (sift_spool_budget(mem_cap as usize)).cast();
        let pooled = sift_format_version >= c_int::from(SIFT_F2_FMT_2_4);
        let eng = Box::new(DepsWriterEngine::new(
            ng,
            hr.n_out,
            pooled,
            spec,
            PG_MAX_ALLOC_SIZE as u64,
        ));
        (*w).rs = Box::into_raw(eng);
        (*w).cb = PgMcxtCallback {
            func: Some(deps_writer_mcxt_reset),
            arg: w.cast(),
            next: ptr::null_mut(),
        };
        MemoryContextRegisterResetCallback(sift_f2c_current_mem_ctx(), &raw mut (*w).cb);
        w
    }
}
pub(crate) unsafe fn sift_deps_writer_max_bytes(w: *const SiftLookupDepsWriter) -> u64 {
    unsafe {
        if w.is_null() {
            return 0;
        }
        let rs = (*w).rs;
        if rs.is_null() { 0 } else { (*rs).max_bytes }
    }
}
pub(crate) unsafe fn sift_deps_writer_used_bytes(w: *const SiftLookupDepsWriter) -> u64 {
    unsafe {
        if w.is_null() {
            return 0;
        }
        let (spool, rs) = ((*w).spool, (*w).rs);
        if spool.is_null() || rs.is_null() {
            return 0;
        }
        let sp_len = sift_spool_len(spool.cast());
        (*rs).used_bytes(sp_len)
    }
}
pub(crate) unsafe fn sift_deps_writer_mark_candidate(w: *mut SiftLookupDepsWriter, g: u32) {
    unsafe {
        if w.is_null() {
            return;
        }
        let rs = (*w).rs;
        if !rs.is_null() {
            (*rs).mark_candidate(g);
        }
    }
}
struct DepsWriterAddImplArgs {
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: *const SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs_data: *const c_char,
    refs_len: u32,
    src_pooled: bool,
    src_n_out: u16,
    src_pool_nstrings: u32,
    src_pool_offs: *const u32,
    src_pool_bytes: *const c_char,
}
unsafe fn deps_writer_add_impl(
    DepsWriterAddImplArgs {
        w,
        g,
        gd,
        fks,
        maps,
        refs_data,
        refs_len,
        src_pooled,
        src_n_out,
        src_pool_nstrings,
        src_pool_offs,
        src_pool_bytes,
    }: DepsWriterAddImplArgs,
) {
    unsafe {
        crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_DEPS_ENCODE_REFS);
        if w.is_null() || gd.is_null() {
            return;
        }
        let (spool, rs) = ((*w).spool, (*w).rs);
        if rs.is_null() {
            return;
        }
        let sp_len = sift_spool_len(spool.cast());
        let bytes = {
            let (eng, gdc) = (&mut *rs, &*gd);
            let (fks_sl, maps_sl, refs_sl) = (
                opt_slice(fks, gdc.n_fks as usize),
                opt_slice(maps, gdc.n_maps as usize),
                opt_slice(refs_data.cast::<u8>(), refs_len as usize),
            );
            let src_pool =
                read_src_pool(src_pooled, src_pool_nstrings, src_pool_offs, src_pool_bytes);
            let out = eng.add_granule(AddGranuleArgs {
                g,
                spool_len: sp_len,
                gd: GranDepsSummary {
                    fk_min: gdc.fk_min,
                    fk_max: gdc.fk_max,
                    fk_bloom: gdc.fk_bloom,
                    map_bloom: gdc.map_bloom,
                    n_fks: gdc.n_fks,
                    n_maps: gdc.n_maps,
                },
                fks: fks_sl,
                maps: maps_sl,
                refs_data: refs_sl,
                src_pooled,
                src_n_out,
                src_pool,
            });
            visit_varint_puts(eng);
            out
        };
        spool_write_vec(spool, bytes);
    }
}
pub unsafe extern "C" fn sift_deps_writer_add(
    w: *mut SiftLookupDepsWriter,
    g: u32,
    gd: *const SiftDerivedGranDeps,
    fks: *const i64,
    maps: *const i64,
    refs_data: *const c_char,
    refs_len: u32,
) {
    unsafe {
        let n_out = if w.is_null() { 1 } else { (*w).n_out };
        deps_writer_add_impl(DepsWriterAddImplArgs {
            w,
            g,
            gd,
            fks,
            maps,
            refs_data,
            refs_len,
            src_pooled: false,
            src_n_out: n_out,
            src_pool_nstrings: 0,
            src_pool_offs: ptr::null(),
            src_pool_bytes: ptr::null(),
        });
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
        crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_DEPS_COPY_SLOT);
        if w.is_null() {
            return true;
        }
        let (spool, rs) = ((*w).spool, (*w).rs);
        if rs.is_null() {
            return true;
        }
        if !crate::host::sift_derived_list_granule_dependent(src, src_g) {
            (*rs).mark_bypass(dst_g);
            return true;
        }
        let sr = &*src;
        let src_n_out = u16::from_le_bytes([sr.hdr.pad_mid[102], sr.hdr.pad_mid[103]]);
        let spec64 = if !rdep.is_null() {
            make_lookup_spec(
                sr.hdr.lk_attr_attnum,
                sr.hdr.lk_key_attnum[0],
                sr.hdr.lk_key_attnum[1],
            )
        } else {
            0
        };
        if !recompute_routes && !sr.deps_v2_slots.is_null() {
            let s = &*sr.deps_v2_slots.add(src_g as usize);
            let fk_ok = s.fk_codec == SIFT_LDEP_CODEC_NONE
                || s.fk_codec == SIFT_LDEP_CODEC_FIXED64
                || s.fk_codec == SIFT_LDEP_CODEC_PACKED_OFF;
            let map_ok =
                s.map_codec == SIFT_LDEP_CODEC_NONE || s.map_codec == SIFT_LDEP_CODEC_FIXED64;
            if fk_ok && map_ok {
                let src_pooled = !sr.deps_v2_hdr.is_null()
                    && ((*sr.deps_v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
                let sp_len = sift_spool_len(spool.cast());
                let app = {
                    let (eng, data_sl) = (
                        &mut *rs,
                        opt_slice(sr.deps_v2_data, sr.deps_v2_len as usize),
                    );
                    let src_pool = read_src_pool(
                        src_pooled,
                        sr.deps_pool_nstrings,
                        sr.deps_pool_offs,
                        sr.deps_pool_bytes,
                    );
                    let app = eng.copy_v2_slot(CopyV2SlotArgs {
                        dst_g,
                        spool_len: sp_len,
                        src_slot: slot_to_rs(s),
                        src_data: data_sl,
                        src_pooled,
                        src_n_out,
                        src_pool,
                        want_rdep: !rdep.is_null(),
                    });
                    visit_varint_puts(eng);
                    app
                };
                emit_slot_append(&mut *(w), rdep, spec64, dst_g, app);
                return true;
            }
        }
        let (refs_ptr, refs_len): (*const c_char, u32) = if !sr.deps_v2_slots.is_null() {
            let s = &*sr.deps_v2_slots.add(src_g as usize);
            if s.refs_len == 0 {
                (*rs).mark_candidate(dst_g);
                return true;
            }
            (sr.deps_v2_data.add(s.refs_off as usize).cast(), s.refs_len)
        } else if !sr.refs.is_null() && (sr.hdr.flags & SIFT_DERIVED_LIST_DEPS) != 0 {
            let span = *sr.refs.add(src_g as usize);
            if (span.len as usize) < size_of::<SiftDerivedGranDeps>() {
                (*rs).mark_candidate(dst_g);
                return true;
            }
            let base = sr.ref_data.add(span.off as usize);
            if !recompute_routes {
                let sp_len = sift_spool_len(spool.cast());
                let app = {
                    let (eng, span_sl) = (&mut *rs, opt_slice(base, span.len as usize));
                    let app = eng.copy_v1_slot(dst_g, sp_len, span_sl, src_n_out, !rdep.is_null());
                    visit_varint_puts(eng);
                    app
                };
                emit_slot_append(&mut *(w), rdep, spec64, dst_g, app);
                return true;
            }
            let mut old_gd = SiftDerivedGranDeps::default();
            ptr::copy_nonoverlapping(
                base,
                (&raw mut old_gd).cast::<u8>(),
                size_of::<SiftDerivedGranDeps>(),
            );
            let prefix = (size_of::<SiftDerivedGranDeps>() as u64)
                + (u64::from(old_gd.n_fks) + u64::from(old_gd.n_maps)) * 8;
            if prefix >= u64::from(span.len) {
                (*rs).mark_candidate(dst_g);
                return true;
            }
            (base.add(prefix as usize).cast(), span.len - (prefix as u32))
        } else {
            (*rs).mark_candidate(dst_g);
            return true;
        };
        let mut gbuf = SiftGranDepsBuf {
            fks: ptr::null_mut(),
            n_fks: 0,
            cap_fks: 0,
            maps: ptr::null_mut(),
            n_maps: 0,
            cap_maps: 0,
        };
        let mut deps_hdr = SiftDerivedGranDeps::default();
        if deps_replay_refs(DepsReplayRefsArgs {
            src,
            refs_ptr,
            refs_len,
            cache,
            spec_sig,
            rdep,
            dst_slot: dst_g,
            gbuf: &mut gbuf,
        }) {
            let src_pooled = !sr.deps_v2_slots.is_null()
                && !sr.deps_v2_hdr.is_null()
                && ((*sr.deps_v2_hdr).flags & SIFT_LDEP_HDR_REFS_POOLED) != 0;
            let _ = sift_gran_deps_finish(&mut gbuf, &mut deps_hdr);
            deps_writer_add_impl(DepsWriterAddImplArgs {
                w,
                g: dst_g,
                gd: &deps_hdr,
                fks: gbuf.fks,
                maps: gbuf.maps,
                refs_data: refs_ptr,
                refs_len,
                src_pooled,
                src_n_out,
                src_pool_nstrings: if src_pooled { sr.deps_pool_nstrings } else { 0 },
                src_pool_offs: if src_pooled {
                    sr.deps_pool_offs
                } else {
                    ptr::null()
                },
                src_pool_bytes: if src_pooled {
                    sr.deps_pool_bytes
                } else {
                    ptr::null()
                },
            });
        } else {
            (*rs).mark_candidate(dst_g);
        }
        if !gbuf.fks.is_null() {
            sift_host_free(gbuf.fks);
        }
        if !gbuf.maps.is_null() {
            sift_host_free(gbuf.maps);
        }
        true
    }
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
                sift_spool_seek(w.spool.cast(), sp_off);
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
        crate::host::f2c_phase_visit(crate::f2::consts::F2C_PV_DEPS_SEC_SERIALIZE);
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
            let plan = (*rs).finalize(ng, data_bytes, rdep_len);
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
        if !wr.rs.is_null() {
            drop(Box::from_raw(wr.rs));
            wr.rs = ptr::null_mut();
        }
        if !wr.spool.is_null() {
            let sp = wr.spool;
            wr.spool = ptr::null_mut();
            sift_spool_close(sp.cast());
        }
    }
}
