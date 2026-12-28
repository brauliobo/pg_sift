use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_f2s_diff_parts;
use super::ctree_flip::{
    sift_rs_f2b_fast_flip_build_plan, sift_rs_f2b_fast_flip_find_hdr,
    sift_rs_f2b_fast_flip_inplace_check,
};
use super::hooks_exec::{FlipFillOpC, sift_rs_f2b_fast_flip_fill_plan};
use super::hot_cache_mvcc::sift_scope_hot_cache_forget;
use super::mem_repl_rt::sift_f2b_hook_mem_leaf;
use super::mem_replace::sift_rs_f2b_mem_open;
use super::pack_open::CSiftManifestScopeRef;
use super::pairs_probe::sift_rs_f2b_key_map;
use super::pg_leaf::{
    sift_f2b_hook_ctree_packed_read, sift_pg_colz_require, sift_pg_invariant_fail,
    sift_pg_manifest_new_gen, sift_pg_part_read_sec_bytes, sift_pg_seg_corrupt,
};
use super::scan_storage::sift_rs_f2b_write_sections;
use super::v3_rt::{sift_pg_pairs_multiset, sift_pg_v3_load_pairs};
use crate::c::sift_host_free;
use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePairMapC, StringInfoDataC,
};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_diff, sift_rs_f2a_spm_free};
use crate::scope::store::cfg::rt::{
    sift_f2b_hook_cfg_build, sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported,
};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::chunk::part_pack::sift_rs_f2b_lz4_pack;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::cow::root::sift_rs_f2b_write_root_header;
#[cfg(feature = "testing")]
use crate::scope::store::pg::sift_pg_fast_flip_verify_crc;
use crate::scope::store::pg::{
    count_flipped_refresh, count_patched_refresh, count_rebuilt_refresh,
    sift_pg_fast_flip_xlog_patch, sift_pg_v3_build_one, sift_pg_v3_prebuilt_open,
    sift_pg_v3_refresh_write, sift_pg_v3_spec_for_flip,
};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::types::{CSecInput, sift_pg_rel_locator_copy};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PART_FLAG_INLINE_STREAM};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
const SIFT_SCOPE_CTREE_MAGIC: u32 = 0x5343_5432;
const SIFT_SCOPE_CTREE_VER_V4: u16 = 4;
#[cfg(feature = "testing")]
use crate::f2::consts::SIFT_SEC_FLAG_NO_CRC;
use crate::f2::consts::{SEC_SCOPE_HDR, SIFT_SCOPE_CTREE_MAX_CHUNKS};
use crate::f2::scope::common::{SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT};
use crate::f2::scope::common::{
    SIFT_SCOPEREF_ACTIVE, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED,
};
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct CFlipSpan {
    dst: u64,
    src: u64,
    len: u64,
}
#[repr(C)]
struct CFlipCtx {
    r: *const CScopeChunkReader,
    meta: *const u8,
    mlen: u64,
    hot: *const u8,
    hlen: u64,
    sp: *const CFlipSpan,
    nsp: i32,
    cur: i32,
}
#[repr(C)]
struct CBuildSpecStampsPrefix {
    _pad0: [u8; 2228],
    stamps: [[u8; 24]; 3],
}
#[repr(C)]
struct CConnKeysFlip {
    keys: *mut i64,
    _pad0: [u8; 16],
    n: u32,
    _pad1: [u8; 12],
}
#[inline]
unsafe fn sift_pg_lz4_decompress(
    src: *const c_char,
    src_len: u32,
    dst: *mut c_char,
    dst_len: u32,
) -> bool {
    unsafe {
        crate::host::sift_colz_decompress(
            i32::from(sift_abi::format::SIFT_CC_ALG_LZ4),
            src.cast(),
            src_len as usize,
            dst.cast(),
            dst_len as usize,
        )
    }
}
unsafe fn sift_pg_v3_validate_compat(
    _heap: *mut HostRel,
    _rel: *mut c_void,
    store_ptr: *mut sift_pg_table::types::CSiftF2Store,
    cfg_ptr: *mut c_void,
    old_ptr: *const c_void,
    then_out: &mut *mut SiftScopePairMapC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *then_out = ptr::null_mut();
        let (store, cfg, old) = (
            &*store_ptr.cast::<crate::scope::store::cfg::structs::CF2Store>(),
            &mut *cfg_ptr.cast::<CScopeCfgFull>(),
            &*old_ptr.cast::<SiftScopeMetaC>(),
        );
        let ok = old.hdr.schema_hash == u64::from((*store.schema).hash)
            && super::scope_open_rt::sift_f2s_base_bins_match(cfg, old)
            && crate::scope::store::cfg::maps::sift_f2s_map_cuts_match(
                cfg_ptr,
                (&raw const old.map_meas).cast(),
            )
            && crate::scope::store::list::meas_rt::sift_f2s_lists_buckets_match(store, cfg, old)
            && crate::scope::store::cfg::maps::sift_f2s_maps_of(cfg_ptr, store_ptr, old_ptr)
            && crate::scope::store::list::meas_rt::sift_f2s_lists_of(cfg, store, old)
            && super::scope_open_rt::sift_f2s_stored_measures(cfg, old) == cfg.shape.nmeas
            && ((old.hdr.flags & (1u32 << 19)) != 0) == (cfg.shape.ndsets > 0)
            && (if cfg.shape.ndsets >= 2 {
                cfg.dset_filter_meas
            } else {
                -1
            }) == crate::f2::cube::object::sift_scope_dset_filter_meas(
                &*old_ptr.cast::<SiftScopeMetaC>(),
            )
            && (old.hdr.flags & ((1u32 << 1) | 32)) == 0;
        if ok {
            crate::f2::cube::route::sift_rs_f2a_scope_member_pairmap(old_ptr, then_out, err)
        } else {
            SiftStatus::Ok
        }
    }
}
pub(crate) unsafe fn sift_f2b_hook_prebuildable_run(
    rel: *mut HostRel,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut st_ptr = ptr::null_mut();
        crate::try_status!(super::absorb_rt::sift_pg_f2_store_open(
            rel,
            &mut st_ptr,
            err
        ));
        let st = &*st_ptr.cast::<CF2Store>();
        let ns = sift_f2b_hook_cfg_nscopes(st_ptr);
        *ok_out = false;
        for s in 0..ns {
            if !sift_f2b_hook_cfg_supported(rel.cast(), st_ptr, s) {
                continue;
            }
            let mut cfg = CScopeCfgFull::default();
            crate::try_status!(sift_f2b_hook_cfg_build(rel, st_ptr, s, &raw mut cfg, err));
            let col = (*st.schema).cols.add(cfg.member_leaf as usize);
            if !sift_f2b_hook_mem_leaf(col) && !sift_pg_pairs_multiset(rel.cast(), cfg.spec.cast())
            {
                *ok_out = true;
                break;
            }
        }
        SiftStatus::Ok
    }
}
unsafe extern "C" fn fill_patch_cb(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    unsafe {
        let c = &mut *arg.cast::<CFlipCtx>();
        let mut ops = [FlipFillOpC::default(); 64];
        let (mut nops, mut bad_off) = (0u32, 0u64);
        let ok = sift_rs_f2b_fast_flip_fill_plan(
            crate::scope::store::hooks_exec::SiftRsF2bFastFlipFillPlanArgs {
                mlen: c.mlen,
                hlen: c.hlen,
                spans: c.sp.cast(),
                nspans: c.nsp as u32,
                cur_io: &mut c.cur,
                off,
                len,
                ops_out: ops.as_mut_ptr(),
                max_ops: ops.len() as u32,
                nops_out: &mut nops,
                bad_off_out: &mut bad_off,
            },
        );
        if !ok {
            pg_global::call(|eb| {
                sift_pg_invariant_fail(c"scope fast_flip: offset past stream end".as_ptr(), eb)
            });
            return;
        }
        let r = &*c.r;
        for op in ops.iter().take(nops as usize) {
            let dst = out.cast::<u8>().add(op.dst_off as usize);
            if op.kind == 0 {
                ptr::copy_nonoverlapping(c.meta.add(op.src_off as usize), dst, op.len as usize);
            } else if op.kind == 1 {
                ptr::copy_nonoverlapping(c.hot.add(op.src_off as usize), dst, op.len as usize);
            } else if op.kind == 2 {
                ptr::write_bytes(dst, 0, op.len as usize);
            } else {
                pg_rs_call(r.rel, |eb| {
                    sift_pg_part_read_sec_bytes(
                        r.rel,
                        r.part,
                        r.sec.cast(),
                        op.src_off,
                        op.len,
                        dst.cast(),
                        eb,
                    )
                });
            }
        }
    }
}
struct FastFlipInplaceArgs<'a0, 'a1, 'a2, 'a3> {
    rel: *mut HostRel,
    ord: i32,
    r: &'a0 CScopeChunkReader,
    cth: &'a1 CScopeChunkTreeHdr,
    nd: *const c_char,
    nl: u32,
    nkeys: u32,
    sref: &'a2 mut CSiftManifestScopeRef,
    err: &'a3 mut SiftErrBuf,
}
unsafe fn fast_flip_inplace(
    FastFlipInplaceArgs {
        rel,
        ord,
        r,
        cth,
        nd,
        nl,
        nkeys,
        sref,
        err,
    }: FastFlipInplaceArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        if r.part.is_null() || r.sec.is_null() {
            return Ok(false);
        }
        let pt = &*r.part;
        let sec = &*r.sec.cast::<CSiftSecDirEntry>();
        if pt.is_packed
            || !pt.remote.is_null()
            || pt.header_blk == INVALID_BLOCK_NUMBER
            || pt.hdr.nrows != u64::from(nkeys)
            || sec.tag != SEC_SCOPE_HDR
        {
            return Ok(false);
        }
        let inl = (pt.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
        let mut hsp = 0u64;
        if !(sift_rs_f2b_fast_flip_inplace_check(
            crate::scope::store::ctree_flip::SiftRsF2bFastFlipInplaceCheckArgs {
                r: &*(r as *const CScopeChunkReader),
                sec_off: sec.off,
                sec_len: sec.len,
                sec_inline: (sec.flags & SIFT_SEC_FLAG_INLINE) != 0,
                part_inline: inl,
                total_extents: pt.hdr.total_extents,
                stream_bytes: pt.hdr.stream_bytes,
                new_len: nl,
                hsp_out: &mut hsp,
            },
        )) {
            return Ok(false);
        }
        crate::check_status(sift_pg_fast_flip_xlog_patch(
            crate::scope::store::pg::page_patch::SiftPgFastFlipXlogPatchArgs {
                rel,
                r_raw: &*(r as *const CScopeChunkReader),
                cth,
                nd,
                nl,
                hsp,
                inl,
                err,
            },
        ))?;
        let mut loc = sift_abi::ffi::CRelFileLocator::default();
        sift_pg_rel_locator_copy(rel, &mut loc);
        sift_scope_hot_cache_forget(&loc);
        #[cfg(feature = "testing")]
        {
            if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && sec.len <= (64u64 << 20) {
                crate::check_status(sift_pg_fast_flip_verify_crc(
                    rel,
                    pt.header_blk,
                    pt.hdr.part_gen,
                    sec.len,
                    err,
                ))?;
            }
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(0, 0);
        }
        *sref = CSiftManifestScopeRef {
            scope_ord: ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: pt.header_blk,
            meta_gen: pt.hdr.part_gen,
        };
        Ok(true)
    }
}
struct FastFlipWriteArgs<'a0, 'a1, 'a2> {
    rel: *mut HostRel,
    ord: i32,
    old: &'a0 SiftScopeMetaC,
    spec_ptr: *const CBuildSpecStampsPrefix,
    gen_id: u64,
    nkeys: u32,
    sref: &'a1 mut CSiftManifestScopeRef,
    err: &'a2 mut SiftErrBuf,
}
unsafe fn fast_flip_write(
    FastFlipWriteArgs {
        rel,
        ord,
        old,
        spec_ptr,
        gen_id,
        nkeys,
        sref,
        err,
    }: FastFlipWriteArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        if old.chunk_reader.is_null() {
            return Ok(false);
        }
        let r = &*old.chunk_reader.cast::<CScopeChunkReader>();
        if r.hdr.magic != SIFT_SCOPE_CTREE_MAGIC
            || (r.hdr.version != SIFT_SCOPE_CTREE_VER_OPT_SPLIT
                && r.hdr.version != SIFT_SCOPE_CTREE_VER
                && r.hdr.version != SIFT_SCOPE_CTREE_VER_V4)
            || r.hdr.nchunks == 0
            || r.hdr.nchunks > SIFT_SCOPE_CTREE_MAX_CHUNKS
            || r.hdr.hot_hdr_raw_len == 0
        {
            return Ok(false);
        }
        let hp = r.dict_start.saturating_sub(r.hot_hdr_start);
        let tp = r.rawlen.saturating_sub(r.tail_start);
        if hp + tp != u64::from(r.hdr.hot_hdr_raw_len) || tp < 16 {
            return Ok(false);
        }
        let mut hraw = vec![0u8; r.hdr.hot_hdr_raw_len as usize];
        let compressed = r.hdr.hot_hdr_len != r.hdr.hot_hdr_raw_len;
        let mut pk = if compressed {
            vec![0u8; r.hdr.hot_hdr_len as usize]
        } else {
            Vec::new()
        };
        let dst_ptr = if compressed {
            pk.as_mut_ptr()
        } else {
            hraw.as_mut_ptr()
        };
        crate::check_status(sift_f2b_hook_ctree_packed_read(
            old.chunk_reader,
            u64::from(r.hdr.hot_hdr_off),
            u64::from(r.hdr.hot_hdr_len),
            dst_ptr.cast(),
            err,
        ))?;
        if compressed {
            crate::check_status(sift_pg_colz_require(
                i32::from(SIFT_CC_ALG_LZ4),
                c"scope hot header".as_ptr(),
                err,
            ))?;
            if !sift_pg_lz4_decompress(
                pk.as_ptr().cast(),
                r.hdr.hot_hdr_len,
                hraw.as_mut_ptr().cast(),
                r.hdr.hot_hdr_raw_len,
            ) {
                let pgen = (*r.part).hdr.part_gen;
                return Err(sift_pg_seg_corrupt(
                    r.rel,
                    pgen,
                    c"Invalid compressed scope hot header.".as_ptr(),
                    err,
                ));
            }
        }
        if r.hdr.hot_hdr_crc != crc32c(&hraw) {
            let pgen = (*r.part).hdr.part_gen;
            return Err(sift_pg_seg_corrupt(
                r.rel,
                pgen,
                c"Scope hot header checksum mismatch.".as_ptr(),
                err,
            ));
        }
        let mut hbuf = 0u64;
        if !sift_rs_f2b_fast_flip_find_hdr(
            &hraw[..r.hdr.hot_hdr_raw_len as usize],
            r.hot_hdr_start,
            r.dict_start,
            r.tail_start,
            r.rawlen,
            size_of::<SiftScopeMetaHeaderC>() as u64,
            &mut hbuf,
        ) {
            return Ok(false);
        }
        let mut mh = SiftScopeMetaHeaderC::default();
        ptr::copy_nonoverlapping(
            hraw.as_ptr().add(hbuf as usize),
            (&raw mut mh).cast::<u8>(),
            size_of::<SiftScopeMetaHeaderC>(),
        );
        mh.meta_epoch = gen_id;
        let spec_stamps = &(*spec_ptr).stamps;
        ptr::copy_nonoverlapping(
            spec_stamps.as_ptr().cast::<u8>(),
            mh.stamps.as_mut_ptr().cast::<u8>(),
            size_of::<[[u8; 24]; 3]>(),
        );
        ptr::copy_nonoverlapping(
            (&raw const mh).cast::<u8>(),
            hraw.as_mut_ptr().add(hbuf as usize),
            size_of::<SiftScopeMetaHeaderC>(),
        );
        let mut cth = r.hdr;
        cth.hot_hdr_crc = crc32c(&hraw);
        let mut hlz4: StringInfoDataC = FromZeros::new_zeroed();
        crate::check_status(crate::guard::run_ffi(err, || {
            sift_rs_f2b_lz4_pack(
                hraw.as_ptr(),
                u64::from(r.hdr.hot_hdr_raw_len),
                (&raw mut hlz4).cast(),
            )
        }))?;
        cth.hot_hdr_len = hlz4.len as u32;
        if r.nextents != 0 {
            let rs = sift_rs_f2b_write_root_header(
                crate::scope::store::cow::ext_rt::SiftF2bHookCowWriteRootHdrRunArgs {
                    rel,
                    ord,
                    old_ptr: old.chunk_reader.cast(),
                    tr: &raw const cth,
                    hot: hlz4.data.cast(),
                    gen_id,
                    nk: nkeys,
                    out: sref,
                    err,
                },
            );
            sift_host_free(hlz4.data);
            rs.into_result()?;
            #[cfg(feature = "testing")]
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(0, 0);
            return Ok(true);
        }
        let did_inplace = fast_flip_inplace(FastFlipInplaceArgs {
            rel,
            ord,
            r,
            cth: &cth,
            nd: hlz4.data,
            nl: hlz4.len as u32,
            nkeys,
            sref,
            err,
        });
        match did_inplace {
            Ok(true) => {
                sift_host_free(hlz4.data);
                return Ok(true);
            }
            Err(st) => {
                sift_host_free(hlz4.data);
                return Err(st);
            }
            Ok(false) => {}
        }
        let mut spans =
            vec![CFlipSpan::default(); 2 * usize::from(SIFT_SCOPE_CTREE_MAX_CHUNKS) + 5];
        let mut pfx_data = ptr::null_mut();
        let (mut mend, mut pos) = (0u64, 0u64);
        let (mut nfl, mut plan_ok) = (0i32, false);
        let rs = crate::guard::run_ffi(err, || {
            sift_rs_f2b_fast_flip_build_plan(
                crate::scope::store::ctree_flip::SiftRsF2bFastFlipBuildPlanArgs {
                    r: old.chunk_reader.cast(),
                    hlz4_len: hlz4.len as u32,
                    new_hot_hdr_crc: cth.hot_hdr_crc,
                    pfx_out: &mut pfx_data,
                    pfx_len_out: &mut mend,
                    spans_out: spans.as_mut_ptr().cast(),
                    nspans_out: &mut nfl,
                    total_pos_out: &mut pos,
                    ok_out: &mut plan_ok,
                },
            )
        });
        if rs != SiftStatus::Ok || !plan_ok {
            sift_host_free(hlz4.data);
            return if rs != SiftStatus::Ok {
                Err(rs)
            } else {
                Ok(false)
            };
        }
        let mut ctx = CFlipCtx {
            r,
            meta: pfx_data,
            mlen: mend,
            hot: hlz4.data.cast(),
            hlen: hlz4.len as u64,
            sp: spans.as_ptr(),
            nsp: nfl,
            cur: 0,
        };
        let sec = CSecInput::from_fill(
            SEC_SCOPE_HDR,
            SIFT_SEC_FLAG_REQUIRED,
            pos,
            fill_patch_cb,
            (&raw mut ctx).cast(),
        );
        let rs = sift_rs_f2b_write_sections(
            crate::scope::store::storage_rt::SiftF2bHookWriteSectionsRunArgs {
                rel,
                ord,
                sec: &raw const sec,
                nsec: 1,
                gen_id,
                nkeys,
                part: ptr::null_mut(),
                out: sref,
                err,
            },
        );
        #[cfg(feature = "testing")]
        if rs == SiftStatus::Ok {
            let bc: i64 = spans
                .iter()
                .take(nfl.max(0) as usize)
                .map(|s| s.len as i64)
                .sum();
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(i64::from(nfl), bc);
        }
        sift_pg_base::guard::free_opt(pfx_data);
        sift_host_free(hlz4.data);
        if rs != SiftStatus::Ok {
            Err(rs)
        } else {
            Ok(true)
        }
    }
}
pub(crate) struct SiftF2bHookValidateOneRunArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) rel: *mut HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) base_ptr: *const c_void,
    pub(crate) mr: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) ref_out: *mut CSiftManifestScopeRef,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2b_hook_validate_one_run(
    SiftF2bHookValidateOneRunArgs {
        heap,
        rel,
        store,
        base_ptr,
        mr,
        snap,
        ref_out,
        err,
    }: SiftF2bHookValidateOneRunArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut cfg: CScopeCfgFull = ptr::read(base_ptr.cast::<CScopeCfgFull>());
        let mut old: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut found = false;
        let rs = sift_pg_v3_prebuilt_open(rel, cfg.ord, (&raw mut old).cast(), &mut found, err);
        sift_pg_base::try_status!(rs);
        if !found {
            count_rebuilt_refresh();
            return build_one_ref(heap, rel, store, base_ptr, mr, snap, (ref_out, err));
        }
        let mut then_pm = ptr::null_mut();
        let rs = sift_pg_v3_validate_compat(
            heap,
            rel.cast(),
            store,
            (&raw mut cfg).cast(),
            (&raw const old).cast(),
            &mut then_pm,
            err,
        );
        if rs != SiftStatus::Ok {
            let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
            return rs;
        }
        let mut diff = CSiftF2PartDiff::default();
        sift_f2s_diff_parts(rel, (&raw const old), mr, &mut diff);
        if then_pm.is_null() || diff.added_rows > diff.kept_rows {
            let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
            if !then_pm.is_null() {
                let _ = sift_rs_f2a_spm_free(then_pm, err);
            }
            count_rebuilt_refresh();
            return build_one_ref(heap, rel, store, base_ptr, mr, snap, (ref_out, err));
        }
        let mut mem_p = ptr::null_mut();
        let rs = crate::guard::run_ffi(err, || {
            sift_rs_f2b_mem_open(heap, rel, store, (&raw const cfg).cast(), true, &mut mem_p)
        });
        if rs != SiftStatus::Ok {
            let _ = sift_rs_f2a_spm_free(then_pm, err);
            let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
            return rs;
        }
        cfg.mem = mem_p.cast();
        let (mut km, mut pm) = (ptr::null_mut(), ptr::null_mut());
        let mut rs = sift_rs_f2b_key_map(heap, rel.cast(), cfg.spec.cast(), true, &mut km, err);
        if rs == SiftStatus::Ok {
            rs = sift_pg_v3_load_pairs(
                crate::scope::store::pg::bridge::scan::SiftPgV3LoadPairsArgs {
                    heap,
                    rel,
                    cfg: (&raw const cfg).cast(),
                    snap,
                    km,
                    build_mode: true,
                    out: &mut pm,
                    err,
                },
            );
        }
        let (mut dirty, mut nd) = (ptr::null_mut(), 0u32);
        if rs == SiftStatus::Ok {
            rs = sift_rs_f2a_spm_diff(&*then_pm, pm, &mut dirty, &mut nd, err);
        }
        if rs != SiftStatus::Ok {
            let _ = sift_rs_f2a_spm_free(then_pm, err);
            let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
            return rs;
        }
        let mut ch: CConnKeysFlip = FromZeros::new_zeroed();
        let nn: usize = (0..nd as usize)
            .map(|i| (*dirty.add(i)).nmembers as usize)
            .sum();
        if nn > 0 {
            let keys =
                crate::f2::scope::store::common::host_alloc_cur(nn * 8, false, err).cast::<i64>();
            if keys.is_null() {
                sift_host_free(dirty);
                let _ = sift_rs_f2a_spm_free(then_pm, err);
                let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
                return SiftStatus::ErrOom;
            }
            ch.keys = keys;
            for d in sift_pg_base::guard::opt_slice(dirty, nd as usize) {
                if d.nmembers > 0 {
                    ptr::copy_nonoverlapping(
                        d.members,
                        ch.keys.add(ch.n as usize),
                        d.nmembers as usize,
                    );
                    ch.n += d.nmembers;
                }
            }
        }
        sift_pg_base::guard::free_opt(dirty);
        let (mut sref, mut patched) = (CSiftManifestScopeRef::default(), false);
        if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 && !old.chunk_reader.is_null() {
            let mut gen_id = 0u64;
            rs = sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err);
            let mut spec = [0u64; 2688 / 8];
            if rs == SiftStatus::Ok {
                rs = sift_pg_v3_spec_for_flip(
                    crate::scope::store::pg::bridge::scan::SiftPgV3SpecForFlipArgs {
                        rel,
                        store,
                        cfg: (&raw mut cfg).cast(),
                        old: (&raw const old).cast(),
                        snap,
                        gen_id,
                        spec: spec.as_mut_ptr().cast(),
                        err,
                    },
                );
            }
            if rs == SiftStatus::Ok {
                match fast_flip_write(FastFlipWriteArgs {
                    rel,
                    ord: cfg.ord,
                    old: &old,
                    spec_ptr: spec.as_ptr().cast(),
                    gen_id,
                    nkeys: (*pm).nkeys,
                    sref: &mut sref,
                    err,
                }) {
                    Ok(true) => {
                        count_flipped_refresh();
                        #[cfg(feature = "testing")]
                        {
                            use crate::pg::externs::sift_f2_scope_note;
                            sift_f2_scope_note(c"fast_flip".as_ptr(), false);
                        }
                        let _ = sift_rs_f2a_spm_free(pm, err);
                        patched = true;
                    }
                    Ok(false) => {}
                    Err(st) => rs = st,
                }
            }
        }
        if rs == SiftStatus::Ok && !patched {
            let mut rw_ok = false;
            rs = sift_pg_v3_refresh_write(
                crate::scope::store::pg::bridge::scan::SiftPgV3RefreshWriteArgs {
                    rel,
                    heap,
                    store,
                    cfg: (&raw mut cfg).cast(),
                    mr,
                    snap,
                    old: (&raw mut old).cast(),
                    diff: &diff,
                    ch: (&raw mut ch).cast(),
                    pm,
                    ref_out: &mut sref,
                    ok_out: &mut rw_ok,
                    err,
                },
            );
            if rs == SiftStatus::Ok {
                if !rw_ok {
                    count_rebuilt_refresh();
                    rs = sift_pg_v3_build_one(
                        crate::scope::store::pg::bridge::scan::SiftPgV3BuildOneArgs {
                            heap,
                            rel,
                            store,
                            base: base_ptr,
                            mr,
                            snap,
                            out: &mut sref,
                            err,
                        },
                    );
                } else if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 {
                    count_flipped_refresh();
                } else {
                    count_patched_refresh();
                }
            }
        }
        let _ = sift_rs_f2a_spm_free(then_pm, err);
        let _ = sift_rs_f2a_scope_meta_close(&mut old, err);
        if rs == SiftStatus::Ok {
            *ref_out = sref;
        }
        rs
    }
}

sift_pg_base::from_zeros!(CConnKeysFlip);

#[inline]
unsafe fn build_one_ref(
    heap: *mut HostRel,
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut sift_abi::HostSnap,
    out_err: (*mut CSiftManifestScopeRef, &mut SiftErrBuf),
) -> SiftStatus {
    unsafe {
        sift_pg_v3_build_one(
            crate::scope::store::pg::bridge::scan::SiftPgV3BuildOneArgs {
                heap,
                rel,
                store,
                base,
                mr,
                snap,
                out: out_err.0,
                err: out_err.1,
            },
        )
    }
}
