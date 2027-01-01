use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::pool::sift_scpool_section;
use crate::scope::store::chunk::cow::{CScopeCowDir, CScopeCowSpan, encode_directory};
use crate::scope::store::chunk::cow_plan::{sift_rs_f2b_cow_plan, sift_rs_f2b_cow_write};
use crate::scope::store::chunk::pack_main::sift_rs_f2b_ctree_pack_impl;
#[cfg(feature = "testing")]
use crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::cow::packed_rt::{
    PackedOut, enable_meas_only, file_read_fill_cb, fits_inl, part_cost, write_root_object,
};
use crate::scope::store::dj_rt::sift_pg_col_meta_upgrade_minor;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pg_leaf::sift_host_current_mcxt;
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::{count_cow_bytes, set_packed_temp_bytes};
use crate::scope::store::pg_leaf::{
    sift_pg_col_meta_caps, sift_pg_maint_can_write_since, sift_pg_manifest_new_gen, sift_pg_part_write_cost,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::types::{
    CPartHeaderData, CScopeObjectOutput, CScopeStorageFull, CSecInput, CSiftExtent, extent_slots, payload_pages,
    sift_pg_mem_budget_maint,
};
use crate::scope::store::{SIFT_PAGE_PAYLOAD, SIFT_SCOPE_CHUNK_BYTES};
use core::cell::RefCell;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::pg::BLCKSZ;
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CHUNK_MAX_RAW;
use sift_pg_base::abi::sift_types::CSiftPartDesc;

const SIFT_SCOPE_COMPACT_BYTES: u64 = 2 * (SIFT_SCOPE_CHUNK_BYTES as u64);
use crate::f2::consts::{SEC_SCOPE_COW_DIR, SEC_SCOPE_HDR, SIFT_SMETA_L1_MEAS_ONLY};
use crate::f2::scope::common::{
    SIFT_F21_L1_MEAS_ONLY, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED, SIFT_SMETA_NATIVE_V3,
};
const SIFT_F21_SCOPE_COW_V2: u64 = 1u64 << 19;
use crate::f2::consts::SIFT_F24_REVERSE_DEP_POSTINGS;
use crate::f2::scope::common::{SIFT_F23_PAIR_JOURNAL, SIFT_F23_SCOPE_NATIVE, SIFT_F24_SMP2, SIFT_F25_SCOPE_OPT_SPLIT};
impl CScopeStorageFull {
    pub(crate) unsafe fn write_object(
        &self,
        ord: i32,
        obj: &mut CScopeObjectOutput,
        mut gen_id: u64,
        nk: u32,
        fl: u32,
        old_ptr: *mut CScopeChunkReader,
        cd: *const bool,
        preb: bool,
        pt: *mut CSiftPartDesc,
        started: u64,
    ) -> Result<CSiftManifestScopeRef, sift_host::SiftError> {
        unsafe {
            let mut reference = CSiftManifestScopeRef::default();
            if !self.reserve_publication(started) {
                obj.close();
                return Ok(reference);
            }
            let rel = self.summaries;
            let bld = self.build;
            let cx = sift_pg_base::pg::context(sift_host_current_mcxt());
            let raw = sift_scpool_section(&obj.pool);
            let (mut is_scope_am, mut minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
            sift_pg_col_meta_caps(rel.cast(), &mut is_scope_am, &mut minor, &mut _ext, &mut f25_ok);
            let cow = bld.is_null() && !is_scope_am && minor >= SIFT_F2_FMT_2_1;
            let old = old_ptr;
            let prior = if old.is_null() { ptr::null() } else { (*old).cow };
            let pk_lim = obj.limit.max(sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(2, 1)));
            let mut pk = PackedOut::new(pk_lim, cx, prior.as_ref());
            (pk.marks, pk.refers_to_reused, pk.budgeted) = (!bld.is_null(), cow, true);
            let pk = RefCell::new(pk);
            let mut loc = (!bld.is_null()).then(|| PackedOut::new(pk_lim, cx, None));
            let comp = match sift_rs_f2b_ctree_pack_impl(
                raw,
                &mut *pk.borrow_mut(),
                if preb { ptr::null_mut() } else { old_ptr },
                if preb { ptr::null() } else { cd },
                SIFT_SCOPE_CHUNK_MAX_RAW,
                preb,
            ) {
                Ok(comp) => comp,
                Err(e) => {
                    obj.close();
                    return Err(e);
                }
            };
            obj.close();
            let packed_len = pk.borrow().len();
            let packed = Section::stream(&pk, packed_len);
            let mut op_res: Result<(), sift_host::SiftError> = Ok(());
            if comp {
                if let Some(l) = loc.as_mut() {
                    if self.reserve_publication(started) {
                        let spans = core::mem::replace(&mut pk.borrow_mut().spans, sift_pg_base::pg::PgVec::new_in(cx));
                        let mut cost = 0u64;
                        let mut dir = ptr::null_mut();
                        op_res = sift_rs_f2b_cow_plan(
                            sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                            packed,
                            old_ptr.cast(),
                            &spans,
                            l,
                            &mut cost,
                            &mut dir,
                        );
                        if op_res.is_ok() {
                            let dir_n = (*dir).n;
                            let mut secs = [
                                hdr_sec_input(l),
                                CSecInput {
                                    tag: SEC_SCOPE_COW_DIR,
                                    flags: SIFT_SEC_FLAG_REQUIRED,
                                    _pad0: 0,
                                    data: ptr::null(),
                                    len: size_of::<CScopeCowDir>() as u64
                                        + u64::from(dir_n) * (size_of::<CScopeCowSpan>() as u64),
                                    inline_in_header: false,
                                    _pad1: [0; 7],
                                    fill: None,
                                    fill_arg: ptr::null_mut(),
                                },
                            ];
                            let aligned_s1 = (secs[1].len + 7) & !7;
                            let ninline =
                                ((SIFT_PAGE_PAYLOAD - size_of::<CPartHeaderData>() - 2 * size_of::<CSiftSecDirEntry>())
                                    / size_of::<CSiftExtent>()) as u32;
                            cost += sift_pg_part_write_cost(
                                sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                                payload_pages(l.len() + aligned_s1),
                                ninline,
                            ) + self.publication_cost;
                            if sift_pg_maint_can_write_since(cost, true, started) {
                                let tr: CScopeChunkTreeHdr = packed.read(0)?;
                                let ov2 = tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
                                let cmt = SIFT_F21_SCOPE_COW_V2
                                    | SIFT_F23_PAIR_JOURNAL
                                    | SIFT_F24_REVERSE_DEP_POSTINGS
                                    | if minor >= SIFT_F2_FMT_2_4 { SIFT_F24_SMP2 } else { 0 }
                                    | if ov2 { SIFT_F25_SCOPE_OPT_SPLIT } else { 0 }
                                    | if (fl & SIFT_SMETA_L1_MEAS_ONLY) != 0 { SIFT_F21_L1_MEAS_ONLY } else { 0 }
                                    | if (fl & SIFT_SMETA_NATIVE_V3) != 0 { SIFT_F23_SCOPE_NATIVE } else { 0 };
                                let tgt = if ov2 && f25_ok { SIFT_F2_FMT_2_5 } else { SIFT_F2_FMT_2_4 };
                                op_res = sift_pg_base::guard::call_host(|err| {
                                    sift_pg_col_meta_upgrade_minor(&*rel.cast::<sift_abi::HostRel>(), tgt, cmt, err);
                                    if err.status != SiftStatus::Ok as u32 {
                                        SiftStatus::ErrCorruptIndex
                                    } else {
                                        SiftStatus::Ok
                                    }
                                });
                                if op_res.is_ok() && gen_id == 0 {
                                    op_res = sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id);
                                }
                                if op_res.is_ok() {
                                    op_res = sift_rs_f2b_cow_write(
                                        &*rel.cast::<sift_abi::HostRel>(),
                                        bld.cast(),
                                        packed,
                                        &mut *dir,
                                    );
                                }
                                if op_res.is_ok() {
                                    (*bld.cast::<CDerivedBuildCow>()).cow_clean = true;
                                    op_res = encode_directory(dir).map(|(ptr, len)| {
                                        secs[1].len = len;
                                        secs[1].data = ptr.cast();
                                    });
                                    if op_res.is_ok() {
                                        let mut rd: CSiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
                                        op_res = sift_rs_f2b_write_sections(
                                            &*rel.cast::<sift_abi::HostRel>(),
                                            ord,
                                            secs.as_ptr(),
                                            2,
                                            gen_id,
                                            nk,
                                            &raw mut rd,
                                            &mut reference,
                                        );
                                        if op_res.is_ok() && !pt.is_null() {
                                            ptr::write_unaligned(pt.cast::<CSiftPartDesc>(), rd);
                                        }
                                        #[cfg(feature = "testing")]
                                        if op_res.is_ok() {
                                            set_packed_temp_bytes(pk.borrow().phys_len);
                                            count_cow_bytes(rd.nbytes);
                                            log_cow_stats();
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let tr: CScopeChunkTreeHdr = packed.read(0)?;
                    let hb = u64::from(extent_slots(tr.version, tr.nchunks)) * (BLCKSZ as u64);
                    let rmb = if preb { 2 * hb } else { (2 * SIFT_SCOPE_COMPACT_BYTES).min(2 * hb) };
                    let old_has_ext = !old.is_null() && (*old).nextents != 0;
                    if cow && (packed_len >= SIFT_SCOPE_COMPACT_BYTES.max(rmb) || old_has_ext) {
                        op_res = write_root_object(
                            sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                            ord,
                            &pk,
                            packed,
                            old,
                            gen_id,
                            nk,
                            fl,
                            pt.cast(),
                            started,
                            tr,
                            &mut reference,
                        );
                    } else if sift_pg_maint_can_write_since(
                        part_cost(
                            sift_pg_base::pg::held(rel.cast::<sift_abi::HostRel>()),
                            packed_len,
                            pk.borrow().file.is_none() && fits_inl(packed_len),
                        ) + self.publication_cost,
                        true,
                        started,
                    ) {
                        op_res = enable_meas_only(&*rel.cast::<sift_abi::HostRel>(), fl);
                        if op_res.is_ok() && tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
                            let tgt = if f25_ok { SIFT_F2_FMT_2_5 } else { SIFT_F2_FMT_2_4 };
                            op_res = sift_pg_base::guard::call_host(|err| {
                                sift_pg_col_meta_upgrade_minor(
                                    &*rel.cast::<sift_abi::HostRel>(),
                                    tgt,
                                    SIFT_F25_SCOPE_OPT_SPLIT,
                                    err,
                                );
                                if err.status != SiftStatus::Ok as u32 {
                                    SiftStatus::ErrCorruptIndex
                                } else {
                                    SiftStatus::Ok
                                }
                            });
                        }
                        if op_res.is_ok() && gen_id == 0 {
                            op_res = sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id);
                        }
                        if op_res.is_ok() {
                            let sec = hdr_sec_input(&pk.borrow());
                            op_res = sift_rs_f2b_write_sections(
                                &*rel.cast::<sift_abi::HostRel>(),
                                ord,
                                &raw const sec,
                                1,
                                gen_id,
                                nk,
                                pt.cast(),
                                &mut reference,
                            );
                        }
                    }
                }
            }
            op_res.map(|()| reference)
        }
    }
}
fn hdr_sec_input(out: &PackedOut<'_>) -> CSecInput {
    let file = out.file.as_ref();
    CSecInput {
        tag: SEC_SCOPE_HDR,
        flags: SIFT_SEC_FLAG_REQUIRED,
        _pad0: 0,
        data: if file.is_none() { out.bytes.as_ptr().cast() } else { ptr::null() },
        len: out.len(),
        inline_in_header: false,
        _pad1: [0; 7],
        fill: file.map(|_| file_read_fill_cb as _),
        fill_arg: file.map_or(ptr::null_mut(), |file| ptr::from_ref(file).cast_mut().cast()),
    }
}
#[cfg(feature = "testing")]
fn log_cow_stats() {
    let s = unsafe { &*sift_f2_scope_chunk_stats.as_ptr() };
    crate::scope::store::pg_leaf::debug1_str(&format!(
        "scope derived cow: clean_reencoded={} early_spans={} late_spans={} \
         em_reused={} em_rebuilt={} em_cubes_reencoded={} packed_temp={} written={} \
         reused_chunks={} total_chunks={} rewritten_chunks={}",
        s.clean_payload_bytes_reencoded,
        s.cow_spans_reused_early,
        s.cow_spans_deduped_late,
        s.em_spans_reused_early,
        s.em_spans_rebuilt,
        s.em_cubes_reencoded,
        s.packed_temp_bytes,
        s.cow_bytes_written,
        s.last_reused_chunks,
        s.last_total_chunks,
        s.scope_chunks_rewritten
    ));
}

fn mark_cow_clean(build: &mut SiftDerivedBuild<'_>) {
    build.cow_clean = true;
}

#[test]
fn cow_completion_preserves_build_state() {
    let mut build: SiftDerivedBuild<'_> = sift_pg_base::zero::FromZeros::new_zeroed();
    let state = build.am_state;
    mark_cow_clean(&mut build);
    assert_eq!((build.cow_clean, build.am_state, build.publication_admitted), (true, state, false));
}
