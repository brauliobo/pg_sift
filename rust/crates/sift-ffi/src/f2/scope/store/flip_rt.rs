//! Pure-Rust prebuilt validation and fast-flip runtime orchestration
//! (replaces part 2 of `src/host_pg/f2_scope_pg_v3.c`).

#[cfg(feature = "testing")]
use super::pg_host::sift_pg_fast_flip_verify_crc;
use super::pg_host::{
    sift_pg_fast_flip_xlog_patch, sift_pg_refreshes_inc, sift_pg_v3_build_one,
    sift_pg_v3_prebuilt_open, sift_pg_v3_refresh_write, sift_pg_v3_spec_for_flip,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PART_FLAG_INLINE_STREAM};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;

use crate::c_host::sift_host_free;
use crate::f2::cube::abi::{
    SiftScopeDirtyC, SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePairMapC, StringInfoDataC,
};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_diff, sift_rs_f2a_spm_free};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_f2s_diff_parts;
use super::cfg_rt::{
    sift_f2b_hook_cfg_build, sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported,
};
use super::cfg_structs::{CF2Store, CScopeCfgFull};
use super::chunk_part_pack::sift_rs_f2b_lz4_pack;
use super::chunk_tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use super::cow_root::sift_rs_f2b_write_root_header;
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
use super::refresh_budget::CSiftF2PartDiff;
use super::scan_storage::sift_rs_f2b_write_sections;
use super::store_structs::{CSiftPart, CSiftSecInput, sift_pg_rel_locator_copy};
use super::v3_rt::{sift_pg_pairs_multiset, sift_pg_v3_load_pairs};

const SIFT_SCOPE_CTREE_MAGIC: u32 = 0x5343_5432;
const SIFT_SCOPE_CTREE_VER_V4: u16 = 4;
use crate::f2::scope::common::SIFT_SCOPE_CTREE_VER;
use crate::f2::scope::common::SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
const SIFT_SCOPE_CTREE_MAX_CHUNKS: u16 = 1024;
use crate::f2::scope::common::SIFT_SEC_FLAG_INLINE;
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
const SIFT_SEC_FLAG_NO_CRC: u16 = 1 << 3;
use crate::f2::scope::common::SIFT_SEC_FLAG_REQUIRED;
const SEC_SCOPE_HDR: u16 = 1025;
use crate::f2::scope::common::SIFT_SCOPEREF_ACTIVE;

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
        crate::r3_col_ffi::compress::sift_colz_decompress(
            i32::from(sift_abi::format::SIFT_CC_ALG_LZ4),
            src.cast(),
            src_len as usize,
            dst.cast(),
            dst_len as usize,
        )
    }
}

unsafe fn sift_pg_v3_validate_compat(
    _heap: *mut c_void,
    _rel: *mut c_void,
    store_ptr: *mut c_void,
    cfg_ptr: *mut c_void,
    old_ptr: *const c_void,
    then_out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *then_out = ptr::null_mut() };
    let store = unsafe { &*store_ptr.cast::<super::cfg_structs::CF2Store>() };
    let cfg = unsafe { &mut *cfg_ptr.cast::<CScopeCfgFull>() };
    let old = unsafe { &*old_ptr.cast::<SiftScopeMetaC>() };
    let ok = old.hdr.schema_hash == u64::from(unsafe { (*store.schema).hash })
        && unsafe { super::scope_open_rt::sift_f2s_base_bins_match(cfg, old) }
        && unsafe {
            super::cfg_maps::sift_f2s_map_cuts_match(
                cfg_ptr.cast(),
                (&raw const old.map_meas).cast(),
            )
        }
        && unsafe { super::list_meas_rt::sift_f2s_lists_buckets_match(store, cfg, old) }
        && unsafe { super::cfg_maps::sift_f2s_maps_of(cfg_ptr, store_ptr.cast(), old_ptr) }
        && unsafe { super::list_meas_rt::sift_f2s_lists_of(cfg, store, old) }
        && unsafe { super::scope_open_rt::sift_f2s_stored_measures(cfg, old) } == cfg.shape.nmeas
        && ((old.hdr.flags & (1u32 << 19)) != 0) == (cfg.shape.ndsets > 0)
        && (if cfg.shape.ndsets >= 2 {
            cfg.dset_filter_meas
        } else {
            -1
        }) == unsafe { crate::f2::cube::object::sift_scope_dset_filter_meas(old_ptr.cast()) }
        && (old.hdr.flags & ((1u32 << 1) | 32)) == 0;
    if ok {
        unsafe { crate::f2::cube::route::sift_rs_f2a_scope_member_pairmap(old_ptr, then_out, err) }
    } else {
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_f2b_hook_prebuildable_run(
    rel: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut st_ptr: *mut c_void = ptr::null_mut();
    let rs = unsafe { super::absorb_rt::sift_pg_f2_store_open(rel, &mut st_ptr, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    let st = unsafe { &*st_ptr.cast::<CF2Store>() };
    let ns = unsafe { sift_f2b_hook_cfg_nscopes(st_ptr) };
    unsafe { *ok_out = false };
    for s in 0..ns {
        if !unsafe { sift_f2b_hook_cfg_supported(rel, st_ptr, s) } {
            continue;
        }
        let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
        let rs = unsafe { sift_f2b_hook_cfg_build(rel, st_ptr, s, (&raw mut cfg).cast(), err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let col = unsafe { (*st.schema).cols.add(cfg.member_leaf as usize) };
        if !unsafe { sift_f2b_hook_mem_leaf(col.cast()) }
            && !unsafe { sift_pg_pairs_multiset(rel, cfg.spec.cast()) }
        {
            unsafe { *ok_out = true };
            break;
        }
    }
    SiftStatus::Ok
}

unsafe extern "C" fn flip_fill_cb(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    let c = unsafe { &mut *arg.cast::<CFlipCtx>() };
    let mut ops = [FlipFillOpC::default(); 64];
    let mut nops = 0u32;
    let mut bad_off = 0u64;
    let ok = unsafe {
        sift_rs_f2b_fast_flip_fill_plan(
            c.mlen,
            c.hlen,
            c.sp.cast(),
            c.nsp as u32,
            &mut c.cur,
            off,
            len,
            ops.as_mut_ptr(),
            ops.len() as u32,
            &mut nops,
            &mut bad_off,
        )
    };
    if !ok {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_pg_invariant_fail(c"scope fast_flip: offset past stream end".as_ptr(), eb)
            });
        }
        return;
    }
    let r = unsafe { &*c.r };
    for op in ops.iter().take(nops as usize) {
        let dst = unsafe { out.cast::<u8>().add(op.dst_off as usize) };
        if op.kind == 0 {
            unsafe {
                ptr::copy_nonoverlapping(c.meta.add(op.src_off as usize), dst, op.len as usize)
            };
        } else if op.kind == 1 {
            unsafe {
                ptr::copy_nonoverlapping(c.hot.add(op.src_off as usize), dst, op.len as usize)
            };
        } else if op.kind == 2 {
            unsafe { ptr::write_bytes(dst, 0, op.len as usize) };
        } else {
            unsafe {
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

#[allow(clippy::too_many_arguments)]
unsafe fn fast_flip_inplace(
    rel: *mut c_void,
    ord: i32,
    r: &CScopeChunkReader,
    cth: &CScopeChunkTreeHdr,
    nd: *const c_char,
    nl: u32,
    nkeys: u32,
    sref: &mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if r.part.is_null() || r.sec.is_null() {
        return Ok(false);
    }
    let pt = unsafe { &*r.part.cast::<CSiftPart>() };
    let sec = unsafe { &*r.sec.cast::<CSiftSecDirEntry>() };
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
    if !unsafe {
        sift_rs_f2b_fast_flip_inplace_check(
            (r as *const CScopeChunkReader).cast(),
            sec.off,
            sec.len,
            (sec.flags & SIFT_SEC_FLAG_INLINE) != 0,
            inl,
            pt.hdr.total_extents,
            pt.hdr.stream_bytes,
            nl,
            &mut hsp,
        )
    } {
        return Ok(false);
    }
    let rs = unsafe {
        sift_pg_fast_flip_xlog_patch(
            rel,
            (r as *const CScopeChunkReader).cast(),
            cth,
            nd,
            nl,
            hsp,
            inl,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    let mut loc = sift_abi::ffi::CRelFileLocator::default();
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        sift_scope_hot_cache_forget(&loc);
    }
    #[cfg(feature = "testing")]
    {
        if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && sec.len <= (64u64 << 20) {
            let rs = unsafe {
                sift_pg_fast_flip_verify_crc(rel, pt.header_blk, pt.hdr.part_gen, sec.len, err)
            };
            if rs != SiftStatus::Ok {
                return Err(rs);
            }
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

#[allow(clippy::too_many_arguments)]
unsafe fn fast_flip_write(
    rel: *mut c_void,
    ord: i32,
    old: &SiftScopeMetaC,
    spec_ptr: *const c_void,
    gen_id: u64,
    nkeys: u32,
    sref: &mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if old.chunk_reader.is_null() {
        return Ok(false);
    }
    let r = unsafe { &*old.chunk_reader.cast::<CScopeChunkReader>() };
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
    let rs = unsafe {
        sift_f2b_hook_ctree_packed_read(
            old.chunk_reader.cast(),
            u64::from(r.hdr.hot_hdr_off),
            u64::from(r.hdr.hot_hdr_len),
            dst_ptr.cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    if compressed {
        let rs = unsafe {
            sift_pg_colz_require(
                i32::from(SIFT_CC_ALG_LZ4),
                c"scope hot header".as_ptr(),
                err,
            )
        };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        if !unsafe {
            sift_pg_lz4_decompress(
                pk.as_ptr().cast(),
                r.hdr.hot_hdr_len,
                hraw.as_mut_ptr().cast(),
                r.hdr.hot_hdr_raw_len,
            )
        } {
            let pgen = unsafe { (*r.part.cast::<CSiftPart>()).hdr.part_gen };
            return Err(unsafe {
                sift_pg_seg_corrupt(
                    r.rel,
                    pgen,
                    c"Invalid compressed scope hot header.".as_ptr(),
                    err,
                )
            });
        }
    }
    if r.hdr.hot_hdr_crc != crc32c(&hraw) {
        let pgen = unsafe { (*r.part.cast::<CSiftPart>()).hdr.part_gen };
        return Err(unsafe {
            sift_pg_seg_corrupt(
                r.rel,
                pgen,
                c"Scope hot header checksum mismatch.".as_ptr(),
                err,
            )
        });
    }
    let mut hbuf = 0u64;
    if !unsafe {
        sift_rs_f2b_fast_flip_find_hdr(
            hraw.as_ptr(),
            r.hdr.hot_hdr_raw_len,
            r.hot_hdr_start,
            r.dict_start,
            r.tail_start,
            r.rawlen,
            size_of::<SiftScopeMetaHeaderC>() as u64,
            &mut hbuf,
        )
    } {
        return Ok(false);
    }
    let mut mh: SiftScopeMetaHeaderC = unsafe { core::mem::zeroed() };
    unsafe {
        ptr::copy_nonoverlapping(
            hraw.as_ptr().add(hbuf as usize),
            (&raw mut mh).cast::<u8>(),
            size_of::<SiftScopeMetaHeaderC>(),
        );
    }
    mh.meta_epoch = gen_id;
    let spec_stamps = unsafe { &(*spec_ptr.cast::<CBuildSpecStampsPrefix>()).stamps };
    unsafe {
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
    }
    let mut cth = r.hdr;
    cth.hot_hdr_crc = crc32c(&hraw);
    let mut hlz4: StringInfoDataC = unsafe { core::mem::zeroed() };
    let rs = unsafe {
        sift_rs_f2b_lz4_pack(
            hraw.as_ptr(),
            u64::from(r.hdr.hot_hdr_raw_len),
            (&raw mut hlz4).cast(),
            err,
        )
    };
    if rs != SiftStatus::Ok {
        return Err(rs);
    }
    cth.hot_hdr_len = hlz4.len as u32;
    if r.nextents != 0 {
        let rs = unsafe {
            sift_rs_f2b_write_root_header(
                rel,
                ord,
                old.chunk_reader.cast(),
                (&raw const cth).cast(),
                hlz4.data.cast(),
                gen_id,
                nkeys,
                sref,
                err,
            )
        };
        unsafe { sift_host_free(hlz4.data.cast()) };
        if rs != SiftStatus::Ok {
            return Err(rs);
        }
        #[cfg(feature = "testing")]
        super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(0, 0);
        return Ok(true);
    }
    let did_inplace = unsafe {
        fast_flip_inplace(
            rel,
            ord,
            r,
            &cth,
            hlz4.data,
            hlz4.len as u32,
            nkeys,
            sref,
            err,
        )
    };
    match did_inplace {
        Ok(true) => {
            unsafe { sift_host_free(hlz4.data.cast()) };
            return Ok(true);
        }
        Err(st) => {
            unsafe { sift_host_free(hlz4.data.cast()) };
            return Err(st);
        }
        Ok(false) => {}
    }
    let mut spans = vec![CFlipSpan::default(); 2 * usize::from(SIFT_SCOPE_CTREE_MAX_CHUNKS) + 5];
    let mut pfx_data: *mut u8 = ptr::null_mut();
    let (mut mend, mut pos) = (0u64, 0u64);
    let mut nfl = 0i32;
    let mut plan_ok = false;
    let rs = unsafe {
        sift_rs_f2b_fast_flip_build_plan(
            old.chunk_reader.cast(),
            hlz4.len as u32,
            cth.hot_hdr_crc,
            &mut pfx_data,
            &mut mend,
            spans.as_mut_ptr().cast(),
            &mut nfl,
            &mut pos,
            &mut plan_ok,
            err,
        )
    };
    if rs != SiftStatus::Ok || !plan_ok {
        unsafe { sift_host_free(hlz4.data.cast()) };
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
    let sec = CSiftSecInput::from_fill(
        SEC_SCOPE_HDR,
        SIFT_SEC_FLAG_REQUIRED,
        pos,
        flip_fill_cb,
        (&raw mut ctx).cast(),
    );
    let rs = unsafe {
        sift_rs_f2b_write_sections(
            rel,
            ord,
            (&raw const sec).cast(),
            1,
            gen_id,
            nkeys,
            ptr::null_mut(),
            sref,
            err,
        )
    };
    #[cfg(feature = "testing")]
    if rs == SiftStatus::Ok {
        let bc: i64 = spans
            .iter()
            .take(nfl.max(0) as usize)
            .map(|s| s.len as i64)
            .sum();
        super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(i64::from(nfl), bc);
    }
    unsafe {
        if !pfx_data.is_null() {
            sift_host_free(pfx_data.cast());
        }
        sift_host_free(hlz4.data.cast());
    }
    if rs != SiftStatus::Ok {
        Err(rs)
    } else {
        Ok(true)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_hook_validate_one_run(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    base_ptr: *const c_void,
    mr: *const c_void,
    snap: *mut c_void,
    ref_out: *mut CSiftManifestScopeRef,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cfg: CScopeCfgFull = unsafe { ptr::read(base_ptr.cast::<CScopeCfgFull>()) };
    let mut old: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut found = false;
    let rs =
        unsafe { sift_pg_v3_prebuilt_open(rel, cfg.ord, (&raw mut old).cast(), &mut found, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    if !found {
        unsafe { sift_pg_refreshes_inc(3) };
        return unsafe { sift_pg_v3_build_one(heap, rel, store, base_ptr, mr, snap, ref_out, err) };
    }
    let mut then_pm: *mut SiftScopePairMapC = ptr::null_mut();
    let rs = unsafe {
        sift_pg_v3_validate_compat(
            heap,
            rel,
            store,
            (&raw mut cfg).cast(),
            (&raw const old).cast(),
            &mut then_pm,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
        return rs;
    }
    let mut diff: CSiftF2PartDiff = unsafe { core::mem::zeroed() };
    unsafe { sift_f2s_diff_parts(rel, (&raw const old).cast(), mr, &mut diff) };
    if then_pm.is_null() || diff.added_rows > diff.kept_rows {
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
        if !then_pm.is_null() {
            let _ = unsafe { sift_rs_f2a_spm_free(then_pm, err) };
        }
        unsafe { sift_pg_refreshes_inc(3) };
        return unsafe { sift_pg_v3_build_one(heap, rel, store, base_ptr, mr, snap, ref_out, err) };
    }
    let mut mem_p: *mut super::mem_replace::CSiftF2Mem = ptr::null_mut();
    let rs = unsafe {
        sift_rs_f2b_mem_open(
            heap,
            rel,
            store,
            (&raw const cfg).cast(),
            true,
            &mut mem_p,
            err,
        )
    };
    if rs != SiftStatus::Ok {
        let _ = unsafe { sift_rs_f2a_spm_free(then_pm, err) };
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
        return rs;
    }
    cfg.mem = mem_p.cast();
    let mut km: *mut c_void = ptr::null_mut();
    let mut pm: *mut SiftScopePairMapC = ptr::null_mut();
    let mut rs = unsafe { sift_rs_f2b_key_map(heap, rel, cfg.spec.cast(), true, &mut km, err) };
    if rs == SiftStatus::Ok {
        rs = unsafe {
            sift_pg_v3_load_pairs(
                heap,
                rel,
                (&raw const cfg).cast(),
                snap,
                km,
                true,
                &mut pm,
                err,
            )
        };
    }
    let mut dirty: *mut SiftScopeDirtyC = ptr::null_mut();
    let mut nd = 0u32;
    if rs == SiftStatus::Ok {
        rs = unsafe { sift_rs_f2a_spm_diff(then_pm, pm, &mut dirty, &mut nd, err) };
    }
    if rs != SiftStatus::Ok {
        let _ = unsafe { sift_rs_f2a_spm_free(then_pm, err) };
        let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
        return rs;
    }
    let mut ch: CConnKeysFlip = unsafe { core::mem::zeroed() };
    let nn: usize = (0..nd as usize)
        .map(|i| unsafe { (*dirty.add(i)).nmembers as usize })
        .sum();
    if nn > 0 {
        let keys = unsafe { crate::f2::scope::store::common::host_alloc_cur(nn * 8, false, err) }
            .cast::<i64>();
        if keys.is_null() {
            unsafe { sift_host_free(dirty.cast()) };
            let _ = unsafe { sift_rs_f2a_spm_free(then_pm, err) };
            let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
            return SiftStatus::ErrOom;
        }
        ch.keys = keys;
        for i in 0..nd as usize {
            let d = unsafe { &*dirty.add(i) };
            if d.nmembers > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(
                        d.members,
                        ch.keys.add(ch.n as usize),
                        d.nmembers as usize,
                    );
                }
                ch.n += d.nmembers;
            }
        }
    }
    if !dirty.is_null() {
        unsafe { sift_host_free(dirty.cast()) };
    }
    let mut sref = CSiftManifestScopeRef::default();
    let mut flipped = false;
    if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 && !old.chunk_reader.is_null() {
        let mut gen_id = 0u64;
        rs = unsafe { sift_pg_manifest_new_gen(rel, 1, &mut gen_id, err) };
        let mut spec = [0u64; 2688 / 8];
        if rs == SiftStatus::Ok {
            rs = unsafe {
                sift_pg_v3_spec_for_flip(
                    rel,
                    store,
                    (&raw mut cfg).cast(),
                    (&raw const old).cast(),
                    snap,
                    gen_id,
                    spec.as_mut_ptr().cast(),
                    err,
                )
            };
        }
        if rs == SiftStatus::Ok {
            match unsafe {
                fast_flip_write(
                    rel,
                    cfg.ord,
                    &old,
                    spec.as_ptr().cast(),
                    gen_id,
                    (*pm).nkeys,
                    &mut sref,
                    err,
                )
            } {
                Ok(true) => {
                    unsafe { sift_pg_refreshes_inc(1) };
                    #[cfg(feature = "testing")]
                    unsafe {
                        unsafe extern "C" {
                            fn sift_f2_scope_note(mode: *const core::ffi::c_char, built: bool);
                        }
                        sift_f2_scope_note(c"fast_flip".as_ptr(), false);
                    }
                    let _ = unsafe { sift_rs_f2a_spm_free(pm, err) };
                    flipped = true;
                }
                Ok(false) => {}
                Err(st) => rs = st,
            }
        }
    }
    if rs == SiftStatus::Ok && !flipped {
        let mut rw_ok = false;
        rs = unsafe {
            sift_pg_v3_refresh_write(
                rel,
                heap,
                store,
                (&raw mut cfg).cast(),
                mr,
                snap,
                (&raw mut old).cast(),
                &diff,
                (&raw mut ch).cast(),
                pm,
                &mut sref,
                &mut rw_ok,
                err,
            )
        };
        if rs == SiftStatus::Ok {
            if !rw_ok {
                unsafe { sift_pg_refreshes_inc(3) };
                rs = unsafe {
                    sift_pg_v3_build_one(heap, rel, store, base_ptr, mr, snap, &mut sref, err)
                };
            } else if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 {
                unsafe { sift_pg_refreshes_inc(1) };
            } else {
                unsafe { sift_pg_refreshes_inc(2) };
            }
        }
    }
    let _ = unsafe { sift_rs_f2a_spm_free(then_pm, err) };
    let _ = unsafe { sift_rs_f2a_scope_meta_close(&mut old, err) };
    if rs == SiftStatus::Ok {
        unsafe { *ref_out = sref };
    }
    rs
}
