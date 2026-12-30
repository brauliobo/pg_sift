use crate::f2::cube::build_run::sift_rs_f2a_scope_inline_pool_cap;
use crate::f2::cube::pool::{sift_scpool_close, sift_scpool_close_unwind, sift_scpool_section};
use crate::scope::store::chunk::cow::{CScopeCowDir, CScopeCowSpan, sift_rs_f2b_cow_encode};
use crate::scope::store::chunk::cow_plan::{sift_rs_f2b_cow_plan, sift_rs_f2b_cow_write};
use crate::scope::store::chunk::pack_main::sift_rs_f2b_ctree_pack_impl;
#[cfg(feature = "testing")]
use crate::scope::store::chunk::tree_types::sift_f2_scope_chunk_stats;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::cow::packed_rt::{
    PackedOut, enable_meas_only, file_read_fill_cb, fits_inl, pappend_cb, part_cost, pmark_cb,
    pmark_reused_cb, pread_cb, pwrite_at_cb, spent_cb, write_root_object,
};
use crate::scope::store::dj_rt::sift_pg_col_meta_upgrade_minor;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::pg_leaf::sift_host_current_mcxt;
#[cfg(feature = "testing")]
use crate::scope::store::pg_leaf::{count_cow_bytes, set_packed_temp_bytes};
use crate::scope::store::pg_leaf::{
    sift_pg_col_meta_caps, sift_pg_maint_can_write_since, sift_pg_manifest_new_gen,
    sift_pg_part_write_cost,
};
use crate::scope::store::scan_storage::sift_rs_f2b_write_sections;
use crate::scope::store::types::{
    CDerivedBuildCow, CPartHeaderData, CScopeObjectOutput, CScopeStorageFull, CScopeWrite,
    CSecInput, CSiftExtent, extent_slots, payload_pages, sift_pg_mem_budget_maint,
};
use crate::scope::store::{CSiftScopeSection, SIFT_PAGE_PAYLOAD, SIFT_SCOPE_CHUNK_BYTES};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_4, SIFT_F2_FMT_2_5};
use sift_abi::pg::BLCKSZ;
use sift_f2_scope_store::chunk_wire::SIFT_SCOPE_CHUNK_MAX_RAW;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::guard::opt_slice;
const SIFT_SCOPE_COMPACT_BYTES: u64 = 2 * (SIFT_SCOPE_CHUNK_BYTES as u64);
use crate::f2::consts::{SEC_SCOPE_COW_DIR, SEC_SCOPE_HDR, SIFT_SMETA_L1_MEAS_ONLY};
use crate::f2::scope::common::{
    SIFT_F21_L1_MEAS_ONLY, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SEC_FLAG_REQUIRED,
    SIFT_SMETA_NATIVE_V3,
};
const SIFT_F21_SCOPE_COW_V2: u64 = 1u64 << 19;
use crate::f2::consts::SIFT_F24_REVERSE_DEP_POSTINGS;
use crate::f2::scope::common::{
    SIFT_F23_PAIR_JOURNAL, SIFT_F23_SCOPE_NATIVE, SIFT_F24_SMP2, SIFT_F25_SCOPE_OPT_SPLIT,
};
pub(crate) unsafe fn sift_f2b_hook_cow_write_object_run(
    st_ptr: *const CScopeStorageFull,
    ord: i32,
    obj_ptr: *mut CScopeObjectOutput,
    mut gen_id: u64,
    nk: u32,
    fl: u32,
    old_ptr: *mut CScopeChunkReader,
    cd: *const bool,
    preb: bool,
    pt: *mut CSiftPartDesc,
    started: u64,
    ref_out: *mut CSiftManifestScopeRef,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *ref_out = CSiftManifestScopeRef::default();
        let mut reserved = false;
        crate::try_status!(crate::status_of(
            err,
            crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_reserve_pub(
                st_ptr.cast(),
                started,
                &mut reserved
            )
        ));
        let obj = &mut *obj_ptr;
        if !reserved {
            sift_scpool_close(&mut obj.pool);
            return SiftStatus::Ok;
        }
        let storage = &*st_ptr.cast::<CScopeStorageFull>();
        let rel = storage.summaries;
        let bld = storage.build;
        let cx = sift_host_current_mcxt().cast::<u8>();
        let raw_c = sift_scpool_section(&obj.pool);
        let raw: CSiftScopeSection = ptr::read((&raw const raw_c).cast());
        let (mut is_scope_am, mut minor, mut _ext, mut f25_ok) = (false, 0u16, false, false);
        sift_pg_col_meta_caps(
            rel.cast(),
            &mut is_scope_am,
            &mut minor,
            &mut _ext,
            &mut f25_ok,
        );
        let cow = bld.is_null() && !is_scope_am && minor >= SIFT_F2_FMT_2_1;
        let old = old_ptr;
        let prior = if old.is_null() {
            ptr::null()
        } else {
            (*old).cow
        };
        let pk_lim = obj
            .limit
            .max(sift_rs_f2a_scope_inline_pool_cap(sift_pg_mem_budget_maint(
                2, 1,
            )));
        let mut pk = Box::new(PackedOut::new(pk_lim, cx.cast(), prior));
        let mut loc = if !bld.is_null() {
            Some(Box::new(PackedOut::new(pk_lim, cx.cast(), ptr::null())))
        } else {
            None
        };
        let mut pw = CScopeWrite {
            append: Some(pappend_cb),
            arg: (&raw mut *pk).cast(),
            len: 0,
            read: Some(pread_cb),
            write_at: Some(pwrite_at_cb),
            stop: Some(spent_cb),
            mark: if !bld.is_null() { Some(pmark_cb) } else { None },
            mark_reused: if !bld.is_null() && !prior.is_null() {
                Some(pmark_reused_cb)
            } else {
                None
            },
            reference_reused: cow,
            _pad: [0; 7],
            borrow: ptr::null(),
            borrow_source: ptr::null(),
        };
        let mut comp = false;
        let pack_st = crate::guard::run_ffi(err, || {
            sift_rs_f2b_ctree_pack_impl(
                &raw const raw,
                (&raw mut pw).cast(),
                if preb { ptr::null_mut() } else { old_ptr },
                if preb { ptr::null() } else { cd },
                SIFT_SCOPE_CHUNK_MAX_RAW,
                preb,
                &mut comp,
            )
        });
        if pack_st != SiftStatus::Ok {
            {
                sift_scpool_close_unwind(&mut obj.pool);
                if let Some(l) = loc.as_mut() {
                    l.close(true, err);
                }
                pk.close(true, err);
            }
            return pack_st;
        }
        sift_scpool_close(&mut obj.pool);
        let mut op_st = SiftStatus::Ok;
        if comp {
            if let Some(l) = loc.as_mut() {
                let mut res2 = false;
                op_st = crate::status_of(
                    err,
                    crate::scope::store::cow::ext_rt::sift_f2b_hook_cow_reserve_pub(
                        st_ptr.cast(),
                        started,
                        &mut res2,
                    ),
                );
                if op_st == SiftStatus::Ok && res2 {
                    let mut lw = CScopeWrite {
                        append: Some(pappend_cb),
                        arg: (&raw mut **l).cast(),
                        len: 0,
                        read: None,
                        write_at: None,
                        stop: None,
                        mark: None,
                        mark_reused: None,
                        reference_reused: false,
                        _pad: [0; 7],
                        borrow: ptr::null(),
                        borrow_source: ptr::null(),
                    };
                    let mut cost = 0u64;
                    let mut dir = ptr::null_mut();
                    op_st = crate::guard::run_ffi(err, || {
                        sift_rs_f2b_cow_plan(
                            rel.cast(),
                            (&raw const pw).cast(),
                            old_ptr.cast(),
                            opt_slice(pk.spans, (pk.nspans as i32).max(0) as usize),
                            pk.nspans as i32,
                            (&raw mut lw).cast(),
                            &mut cost,
                            &mut dir,
                        )
                    });
                    if op_st == SiftStatus::Ok {
                        let dir_n = (*dir).n;
                        let mut secs = [
                            hdr_sec_input(l.file, l.bytes.as_ptr(), lw.len),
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
                        let ninline = ((SIFT_PAGE_PAYLOAD
                            - size_of::<CPartHeaderData>()
                            - 2 * size_of::<CSiftSecDirEntry>())
                            / size_of::<CSiftExtent>())
                            as u32;
                        cost += sift_pg_part_write_cost(
                            rel.cast(),
                            payload_pages(lw.len + aligned_s1),
                            ninline,
                        ) + storage.publication_cost;
                        if sift_pg_maint_can_write_since(cost, true, started) {
                            let mut tr = CScopeChunkTreeHdr::default();
                            pread_cb(
                                pw.arg,
                                0,
                                size_of::<CScopeChunkTreeHdr>() as u64,
                                (&raw mut tr).cast(),
                            );
                            let ov2 = tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
                            let cmt = SIFT_F21_SCOPE_COW_V2
                                | SIFT_F23_PAIR_JOURNAL
                                | SIFT_F24_REVERSE_DEP_POSTINGS
                                | if minor >= SIFT_F2_FMT_2_4 {
                                    SIFT_F24_SMP2
                                } else {
                                    0
                                }
                                | if ov2 { SIFT_F25_SCOPE_OPT_SPLIT } else { 0 }
                                | if (fl & SIFT_SMETA_L1_MEAS_ONLY) != 0 {
                                    SIFT_F21_L1_MEAS_ONLY
                                } else {
                                    0
                                }
                                | if (fl & SIFT_SMETA_NATIVE_V3) != 0 {
                                    SIFT_F23_SCOPE_NATIVE
                                } else {
                                    0
                                };
                            let tgt = if ov2 && f25_ok {
                                SIFT_F2_FMT_2_5
                            } else {
                                SIFT_F2_FMT_2_4
                            };
                            sift_pg_col_meta_upgrade_minor(rel.cast(), tgt, cmt, err);
                            if err.status != SiftStatus::Ok as u32 {
                                op_st = SiftStatus::ErrCorruptIndex;
                            }
                            if op_st == SiftStatus::Ok && gen_id == 0 {
                                op_st = crate::status_of(
                                    err,
                                    sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id),
                                );
                            }
                            if op_st == SiftStatus::Ok {
                                op_st = crate::guard::run_ffi(err, || {
                                    sift_rs_f2b_cow_write(
                                        rel.cast(),
                                        bld.cast(),
                                        (&raw const pw).cast(),
                                        dir,
                                    )
                                });
                            }
                            if op_st == SiftStatus::Ok {
                                (*bld.cast::<CDerivedBuildCow>()).cow_clean = true;
                                let mut enc_ptr = ptr::null_mut();
                                op_st = crate::status_of(
                                    err,
                                    sift_rs_f2b_cow_encode(dir, &mut secs[1].len, &mut enc_ptr),
                                );
                                if op_st == SiftStatus::Ok {
                                    secs[1].data = enc_ptr.cast();
                                    let mut rd: CSiftPartDesc =
                                        sift_pg_base::zero::FromZeros::new_zeroed();
                                    op_st = crate::status_of(
                                        err,
                                        sift_rs_f2b_write_sections(
                                            rel.cast(),
                                            ord,
                                            secs.as_ptr(),
                                            2,
                                            gen_id,
                                            nk,
                                            &raw mut rd,
                                            ref_out,
                                        ),
                                    );
                                    if op_st == SiftStatus::Ok && !pt.is_null() {
                                        ptr::write_unaligned(pt.cast::<CSiftPartDesc>(), rd);
                                    }
                                    #[cfg(feature = "testing")]
                                    if op_st == SiftStatus::Ok {
                                        set_packed_temp_bytes(pk.phys_len);
                                        count_cow_bytes(rd.nbytes);
                                        log_cow_stats();
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                let mut tr = CScopeChunkTreeHdr::default();
                pread_cb(
                    pw.arg,
                    0,
                    size_of::<CScopeChunkTreeHdr>() as u64,
                    (&raw mut tr).cast(),
                );
                let hb = u64::from(extent_slots(tr.version, tr.nchunks)) * (BLCKSZ as u64);
                let rmb = if preb {
                    2 * hb
                } else {
                    (2 * SIFT_SCOPE_COMPACT_BYTES).min(2 * hb)
                };
                let old_has_ext = !old.is_null() && (*old).nextents != 0;
                if cow && (pw.len >= SIFT_SCOPE_COMPACT_BYTES.max(rmb) || old_has_ext) {
                    op_st = crate::status_of(
                        err,
                        write_root_object(
                            rel.cast(),
                            ord,
                            &pw,
                            old,
                            gen_id,
                            nk,
                            fl,
                            pt.cast(),
                            started,
                            tr,
                            ref_out,
                        ),
                    );
                } else if sift_pg_maint_can_write_since(
                    part_cost(rel.cast(), pw.len, pk.file.is_null() && fits_inl(pw.len))
                        + storage.publication_cost,
                    true,
                    started,
                ) {
                    op_st = crate::status_of(err, enable_meas_only(rel.cast(), fl));
                    if op_st == SiftStatus::Ok && tr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT {
                        let tgt = if f25_ok {
                            SIFT_F2_FMT_2_5
                        } else {
                            SIFT_F2_FMT_2_4
                        };
                        sift_pg_col_meta_upgrade_minor(
                            rel.cast(),
                            tgt,
                            SIFT_F25_SCOPE_OPT_SPLIT,
                            err,
                        );
                        if err.status != SiftStatus::Ok as u32 {
                            op_st = SiftStatus::ErrCorruptIndex;
                        }
                    }
                    if op_st == SiftStatus::Ok && gen_id == 0 {
                        op_st = crate::status_of(
                            err,
                            sift_pg_manifest_new_gen(rel.cast(), 1, &mut gen_id),
                        );
                    }
                    if op_st == SiftStatus::Ok {
                        let sec = hdr_sec_input(pk.file, pk.bytes.as_ptr(), pw.len);
                        op_st = crate::status_of(
                            err,
                            sift_rs_f2b_write_sections(
                                rel.cast(),
                                ord,
                                &raw const sec,
                                1,
                                gen_id,
                                nk,
                                pt.cast(),
                                ref_out,
                            ),
                        );
                    }
                }
            }
        }
        let unwind = op_st != SiftStatus::Ok;
        {
            if let Some(l) = loc.as_mut() {
                l.close(unwind, err);
            }
            pk.close(unwind, err);
        }
        op_st
    })
}
fn hdr_sec_input(file: *mut sift_abi::HostBufFile, bytes: *const u8, len: u64) -> CSecInput {
    CSecInput {
        tag: SEC_SCOPE_HDR,
        flags: SIFT_SEC_FLAG_REQUIRED,
        _pad0: 0,
        data: if file.is_null() {
            bytes.cast()
        } else {
            ptr::null()
        },
        len,
        inline_in_header: false,
        _pad1: [0; 7],
        fill: if file.is_null() {
            None
        } else {
            Some(file_read_fill_cb)
        },
        fill_arg: file.cast(),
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
