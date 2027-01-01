use super::INVALID_BLOCK_NUMBER;
use super::abi::CScopeBuildSpec;
use super::ctree_flip::{sift_rs_f2b_fast_flip_build_plan, sift_rs_f2b_fast_flip_inplace_check};
use super::hooks_exec::{FlipFillOpC, sift_rs_f2b_fast_flip_fill_plan};
use super::hot_cache_mvcc::sift_scope_hot_cache_forget;
use super::mem_repl_rt::sift_f2b_hook_mem_leaf;
use super::mem_replace::sift_rs_f2b_mem_open;
use super::pack_open::CSiftManifestScopeRef;
use super::refresh::main_rt::RefreshInput;
use super::refresh::rt::diff_parts;
use crate::shared::SiftConnKeysC;

use super::pg_leaf::{
    ctree_packed_read, sift_pg_colz_require, sift_pg_invariant_fail, sift_pg_manifest_new_gen,
    sift_pg_part_read_sec_bytes, sift_pg_seg_corrupt,
};
use super::scan_storage::sift_rs_f2b_write_sections;
use super::twohop_rt::load_pairs;
use super::v3_rt::sift_pg_pairs_multiset;
use crate::c::sift_host_free;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeMetaHeaderC, SiftScopePairMapC, StringInfoDataC};
use crate::f2::cube::object::sift_rs_f2a_scope_meta_close;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_diff, sift_rs_f2a_spm_free};
use crate::scope::store::cfg::rt::{sift_f2b_hook_cfg_build, sift_f2b_hook_cfg_nscopes, sift_f2b_hook_cfg_supported};
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::chunk::part_pack::sift_rs_f2b_lz4_pack;
use crate::scope::store::chunk::tree_types::{CScopeChunkReader, CScopeChunkTreeHdr};
use crate::scope::store::cow::root::sift_rs_f2b_write_root_header;
use crate::scope::store::pg::header_patch::{NewHeader, PatchedPart};
#[cfg(feature = "testing")]
use crate::scope::store::pg::sift_pg_fast_flip_verify_crc;
use crate::scope::store::pg::{
    count_flipped_refresh, count_patched_refresh, count_rebuilt_refresh, pg_try_copy, sift_pg_v3_prebuilt_open,
};
use crate::scope::store::refresh::budget::CSiftScopeRefreshBudget;
use crate::scope::store::types::{CSecInput, sift_pg_rel_locator_copy};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftSecDirEntry;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_PART_FLAG_INLINE_STREAM};
use sift_f2_scope_store::ctree_flip_exec::fast_flip_find_meta_hdr_in_hraw;
use sift_f2_wire::page::crc32c;
use sift_pg_base::colz;
const SIFT_SCOPE_CTREE_MAGIC: u32 = 0x5343_5432;
const SIFT_SCOPE_CTREE_VER_V4: u16 = 4;
#[cfg(feature = "testing")]
use crate::f2::consts::SIFT_SEC_FLAG_NO_CRC;
use crate::f2::consts::{SEC_SCOPE_HDR, SIFT_SCOPE_CTREE_MAX_CHUNKS};
use crate::f2::scope::common::{SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT};
use crate::f2::scope::common::{SIFT_SCOPEREF_ACTIVE, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED};
#[derive(Copy, Clone, Default)]
#[repr(C)]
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
unsafe fn validate_compat(
    store: &CF2Store,
    cfg: &mut CScopeCfgFull,
    old: &SiftScopeMetaC,
    then_out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = super::open::bind_summary(cfg, store, old) && old.hdr.flags & ((1u32 << 1) | 32) == 0;
        if ok { crate::f2::cube::route::sift_rs_f2a_scope_member_pairmap(old, then_out) } else { Ok(()) }
    }
}
pub(crate) unsafe fn sift_f2b_hook_prebuildable_run(
    rel: &HostRel,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut st_ptr = ptr::null_mut();
        super::absorb_rt::sift_pg_f2_store_open(Some(rel), &mut st_ptr)?;
        let st = &*st_ptr.cast::<CF2Store>();
        let ns = sift_f2b_hook_cfg_nscopes(st);
        *ok_out = false;
        for s in 0..ns {
            if !sift_f2b_hook_cfg_supported(st, s) {
                continue;
            }
            let mut cfg = CScopeCfgFull::default();
            sift_f2b_hook_cfg_build(rel, st, s, &mut cfg)?;
            let col = (*st.schema).cols.add(cfg.member_leaf as usize);
            if !sift_f2b_hook_mem_leaf(&*col) && !sift_pg_pairs_multiset(&*rel.as_ptr().cast(), &*cfg.spec.cast()) {
                *ok_out = true;
                break;
            }
        }
        Ok(())
    }
}
unsafe extern "C" fn fill_patch_cb(arg: *mut c_void, off: u64, len: u64, out: *mut c_char) {
    unsafe {
        let c = &mut *arg.cast::<CFlipCtx>();
        let mut ops = [FlipFillOpC::default(); 64];
        let (mut nops, mut bad_off) = (0u32, 0u64);
        let ok = sift_rs_f2b_fast_flip_fill_plan(
            c.mlen,
            c.hlen,
            sift_pg_base::guard::opt_slice(c.sp.cast(), (c.nsp as u32) as usize),
            &mut c.cur,
            off,
            len,
            &mut ops,
            &mut nops,
            &mut bad_off,
        );
        if !ok {
            crate::pg_try_fn(core::ptr::null_mut(), || {
                sift_pg_invariant_fail(c"scope fast_flip: offset past stream end".as_ptr())
            });
            return;
        }
        let r = &*c.r;
        for op in ops.iter().take(nops as usize) {
            let dst = out.cast::<u8>().add(op.dst_off as usize);
            if op.kind == 0 {
                sift_pg_base::guard::copy_opt(c.meta.add(op.src_off as usize), dst, op.len as usize);
            } else if op.kind == 1 {
                sift_pg_base::guard::copy_opt(c.hot.add(op.src_off as usize), dst, op.len as usize);
            } else if op.kind == 2 {
                sift_pg_base::guard::opt_slice_mut(dst, op.len as usize).fill(0);
            } else {
                crate::pg_result(r.rel, || {
                    sift_pg_part_read_sec_bytes(
                        r.rel.cast::<sift_abi::HostRel>().as_ref(),
                        r.part,
                        r.sec.cast(),
                        op.src_off,
                        op.len,
                        dst.cast(),
                    )
                });
            }
        }
    }
}
unsafe fn fast_flip_inplace(
    rel: &HostRel,
    ord: i32,
    r: &CScopeChunkReader,
    cth: &CScopeChunkTreeHdr,
    nd: *const c_char,
    nl: u32,
    nkeys: u32,
    sref: &mut CSiftManifestScopeRef,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if r.part.is_null() || r.sec.is_null() {
            return Ok(false);
        }
        let pt = &*r.part;
        let sec = &*r.sec.cast::<CSiftSecDirEntry>();
        if pt.is_packed
            || !pt.remote.is_null()
            || pt.header_blk == INVALID_BLOCK_NUMBER
            || pt.hdr().nrows != u64::from(nkeys)
            || sec.tag != SEC_SCOPE_HDR
        {
            return Ok(false);
        }
        let inl = (pt.hdr().flags & SIFT_PART_FLAG_INLINE_STREAM) != 0;
        let mut hsp = 0u64;
        if !(sift_rs_f2b_fast_flip_inplace_check(
            &*(r as *const CScopeChunkReader),
            sec.off,
            sec.len,
            (sec.flags & SIFT_SEC_FLAG_INLINE) != 0,
            inl,
            pt.hdr().total_extents,
            pt.hdr().stream_bytes,
            nl,
            &mut hsp,
        )) {
            return Ok(false);
        }
        let new = NewHeader {
            header: sift_pg_base::guard::opt_slice(ptr::from_ref(cth).cast(), size_of::<CScopeChunkTreeHdr>()),
            node: sift_pg_base::guard::opt_slice(nd.cast(), nl as usize),
            node_at: u64::from(r.hdr.hot_hdr_off),
            node_room: hsp,
        };
        PatchedPart::new(&*rel.as_ptr(), pt).replace_header(sec, &new, inl)?;
        let mut loc = sift_abi::ffi::CRelFileLocator::default();
        sift_pg_rel_locator_copy(rel.as_ptr(), &mut loc);
        sift_scope_hot_cache_forget(&loc);
        #[cfg(feature = "testing")]
        {
            if (sec.flags & SIFT_SEC_FLAG_NO_CRC) == 0 && sec.len <= (64u64 << 20) {
                sift_pg_fast_flip_verify_crc(rel.as_ptr(), pt.header_blk, pt.hdr().part_gen, sec.len)?;
            }
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(0, 0);
        }
        *sref = CSiftManifestScopeRef {
            scope_ord: ord as u16,
            flags: SIFT_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: pt.header_blk,
            meta_gen: pt.hdr().part_gen,
        };
        Ok(true)
    }
}
unsafe fn fast_flip_write(
    rel: &HostRel,
    ord: i32,
    old: &SiftScopeMetaC,
    spec: &CScopeBuildSpec,
    gen_id: u64,
    nkeys: u32,
    sref: &mut CSiftManifestScopeRef,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if old.chunk_reader.is_null() {
            return Ok(false);
        }
        let r = &mut *old.chunk_reader.cast::<CScopeChunkReader>();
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
        let mut pk = if compressed { vec![0u8; r.hdr.hot_hdr_len as usize] } else { Vec::new() };
        ctree_packed_read(r, u64::from(r.hdr.hot_hdr_off), if compressed { &mut pk } else { &mut hraw })?;
        if compressed {
            sift_pg_colz_require(i32::from(SIFT_CC_ALG_LZ4), c"scope hot header".as_ptr())?;
            if colz::decompress(SIFT_CC_ALG_LZ4, &pk, &mut hraw).is_err() {
                let pgen = (*r.part).hdr().part_gen;
                sift_pg_seg_corrupt(r.rel, pgen, c"Invalid compressed scope hot header.".as_ptr())?;
            }
        }
        if r.hdr.hot_hdr_crc != crc32c(&hraw) {
            let pgen = (*r.part).hdr().part_gen;
            sift_pg_seg_corrupt(r.rel, pgen, c"Scope hot header checksum mismatch.".as_ptr())?;
        }
        let Some(hdr_at) = fast_flip_find_meta_hdr_in_hraw(
            &hraw[..r.hdr.hot_hdr_raw_len as usize],
            r.hot_hdr_start,
            r.dict_start,
            r.tail_start,
            r.rawlen,
            size_of::<SiftScopeMetaHeaderC>() as u64,
        ) else {
            return Ok(false);
        };
        let mut mh = SiftScopeMetaHeaderC::default();
        sift_pg_base::guard::copy_opt(
            hraw.as_ptr().add(hdr_at),
            (&raw mut mh).cast::<u8>(),
            size_of::<SiftScopeMetaHeaderC>(),
        );
        mh.meta_epoch = gen_id;
        mh.stamps = spec.stamps.map(|stamp| stamp.raw);
        sift_pg_base::guard::copy_opt(
            (&raw const mh).cast::<u8>(),
            hraw.as_mut_ptr().add(hdr_at),
            size_of::<SiftScopeMetaHeaderC>(),
        );
        let mut cth = r.hdr;
        cth.hot_hdr_crc = crc32c(&hraw);
        let mut hlz4: StringInfoDataC = sift_pg_base::zero::FromZeros::new_zeroed();
        sift_rs_f2b_lz4_pack(&hraw, &mut hlz4)?;
        cth.hot_hdr_len = hlz4.len as u32;
        if r.nextents != 0 {
            let rs = sift_rs_f2b_write_root_header(
                rel,
                ord,
                &mut *old.chunk_reader.cast(),
                &raw const cth,
                hlz4.data.cast(),
                gen_id,
                nkeys,
                sref,
            );
            sift_host_free(hlz4.data);
            rs?;
            #[cfg(feature = "testing")]
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(0, 0);
            return Ok(true);
        }
        match fast_flip_inplace(rel, ord, r, &cth, hlz4.data, hlz4.len as u32, nkeys, sref) {
            Ok(true) => {
                sift_host_free(hlz4.data);
                return Ok(true);
            }
            Err(e) => {
                sift_host_free(hlz4.data);
                return Err(e);
            }
            Ok(false) => {}
        }
        let mut spans = vec![CFlipSpan::default(); 2 * usize::from(SIFT_SCOPE_CTREE_MAX_CHUNKS) + 5];
        let mut pfx_data = ptr::null_mut();
        let (mut mend, mut pos) = (0u64, 0u64);
        let (mut nfl, mut plan_ok) = (0i32, false);
        let rs = sift_rs_f2b_fast_flip_build_plan(
            &*old.chunk_reader.cast(),
            hlz4.len as u32,
            cth.hot_hdr_crc,
            &mut pfx_data,
            &mut mend,
            spans.as_mut_ptr().cast(),
            &mut nfl,
            &mut pos,
            &mut plan_ok,
        );
        if rs.is_err() || !plan_ok {
            sift_host_free(hlz4.data);
            rs?;
            return Ok(false);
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
        let sec = CSecInput::from_fill(SEC_SCOPE_HDR, SIFT_SEC_FLAG_REQUIRED, pos, fill_patch_cb, &mut ctx);
        let rs = sift_rs_f2b_write_sections(rel, ord, &raw const sec, 1, gen_id, nkeys, ptr::null_mut(), sref);
        #[cfg(feature = "testing")]
        if rs.is_ok() {
            let bc: i64 = spans.iter().take(nfl.max(0) as usize).map(|s| s.len as i64).sum();
            super::prebuilt_lineage::sift_rs_f2b_fast_flip_note(i64::from(nfl), bc);
        }
        sift_pg_base::guard::free_opt(pfx_data);
        sift_host_free(hlz4.data);
        rs?;
        Ok(true)
    }
}
impl super::build_rt::ScopeBuild<'_> {
    pub(crate) unsafe fn validate(self) -> Result<CSiftManifestScopeRef, sift_host::SiftError> {
        unsafe {
            let Self { heap, rel, store, base, mr, snap } = self;
            let mut cfg: CScopeCfgFull = ptr::read(base);
            let mut old: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
            let rebuild = || {
                count_rebuilt_refresh();
                pg_try_copy(|| self.build(false))
            };
            let found = sift_pg_v3_prebuilt_open(sift_pg_base::pg::held(rel), cfg.ord, (&raw mut old).cast())?;
            if !found {
                return rebuild();
            }
            let mut then_pm = ptr::null_mut();
            if let Err(e) = validate_compat(store, &mut cfg, &old, &mut then_pm) {
                let _ = sift_rs_f2a_scope_meta_close(&mut old);
                return Err(e);
            }
            super::Phase::DiffParts.visit();
            let diff = diff_parts(rel, &old, mr, true).inspect_err(|_| {
                if !then_pm.is_null() {
                    let _ = sift_rs_f2a_spm_free(then_pm);
                }
                let _ = sift_rs_f2a_scope_meta_close(&mut old);
            })?;
            if then_pm.is_null() || diff.added_rows > diff.kept_rows {
                let _ = sift_rs_f2a_scope_meta_close(&mut old);
                if !then_pm.is_null() {
                    let _ = sift_rs_f2a_spm_free(then_pm);
                }
                return rebuild();
            }
            let mut mem_p = ptr::null_mut();
            if let Err(e) = sift_rs_f2b_mem_open(
                sift_pg_base::pg::held(heap),
                &*rel,
                ptr::from_ref(store).cast(),
                &cfg,
                true,
                &mut mem_p,
            ) {
                let _ = sift_rs_f2a_spm_free(then_pm);
                let _ = sift_rs_f2a_scope_meta_close(&mut old);
                return Err(e);
            }
            cfg.mem = mem_p.cast();
            let mut pm = ptr::null_mut();
            let mut rs = super::pairs_rt::key_map(heap, rel.cast(), &*cfg.spec, true)
                .and_then(|km| load_pairs(&*heap, &*rel, &cfg, snap, km, true))
                .map(|pairs| pm = pairs);
            let (mut dirty, mut nd) = (ptr::null_mut(), 0u32);
            if rs.is_ok() {
                rs = sift_rs_f2a_spm_diff(&*then_pm, pm, &mut dirty, &mut nd);
            }
            if let Err(e) = rs {
                let _ = sift_rs_f2a_spm_free(then_pm);
                let _ = sift_rs_f2a_scope_meta_close(&mut old);
                return Err(e);
            }
            let mut ch = SiftConnKeysC::default();
            let nn: usize = (0..nd as usize).map(|i| (*dirty.add(i)).nmembers as usize).sum();
            if nn > 0 {
                let keys = match crate::f2::scope::store::common::host_palloc(nn * 8, false) {
                    Ok(p) => p.cast::<i64>(),
                    Err(e) => {
                        sift_host_free(dirty);
                        let _ = sift_rs_f2a_spm_free(then_pm);
                        let _ = sift_rs_f2a_scope_meta_close(&mut old);
                        return Err(e);
                    }
                };
                ch.keys = keys;
                for d in sift_pg_base::guard::opt_slice(dirty, nd as usize) {
                    if d.nmembers > 0 {
                        sift_pg_base::guard::copy_opt(d.members, ch.keys.add(ch.n as usize), d.nmembers as usize);
                        ch.n += d.nmembers;
                    }
                }
            }
            sift_pg_base::guard::free_opt(dirty);
            let (mut sref, mut patched) = (CSiftManifestScopeRef::default(), false);
            if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 && !old.chunk_reader.is_null() {
                let mut gen_id = 0u64;
                rs = sift_pg_manifest_new_gen(rel, 1, &mut gen_id);
                let mut spec: CScopeBuildSpec = sift_pg_base::zero::FromZeros::new_zeroed();
                if rs.is_ok() {
                    rs = pg_try_copy(|| {
                        super::open::sift_f2s_cfg_rings_of(&mut cfg, &*store, &old);
                        super::dims::rt::sift_f2s_dims_of(&mut cfg, &*store, &old);
                        super::build_rt::sift_f2s_spec_init(
                            &*rel,
                            store,
                            &cfg,
                            snap.cast::<sift_abi::HostSnap>().as_ref(),
                            gen_id,
                            &mut spec,
                        );
                    });
                }
                if rs.is_ok() {
                    match fast_flip_write(&*rel, cfg.ord, &old, &spec, gen_id, (*pm).nkeys, &mut sref) {
                        Ok(true) => {
                            count_flipped_refresh();
                            #[cfg(feature = "testing")]
                            {
                                use crate::pg::externs::sift_f2_scope_note;
                                sift_f2_scope_note(c"fast_flip".as_ptr(), false);
                            }
                            let _ = sift_rs_f2a_spm_free(pm);
                            patched = true;
                        }
                        Ok(false) => {}
                        Err(e) => rs = Err(e),
                    }
                }
            }
            if rs.is_ok() && !patched {
                let storage = self.storage();
                let mut rw_ok = false;
                rs = pg_try_copy(|| {
                    let mut input = RefreshInput {
                        storage: &storage,
                        heap,
                        store,
                        base: &cfg,
                        mr,
                        snap,
                        summary: None,
                        skip_parts: true,
                        frontier: 0,
                    };
                    rw_ok = input.write_budgeted(
                        &cfg,
                        &mut old,
                        &diff,
                        &mut ch,
                        pm,
                        &mut sref,
                        &mut CSiftScopeRefreshBudget::default(),
                        false,
                        false,
                        &mut None,
                    );
                });
                if rs.is_ok() {
                    if !rw_ok {
                        rs = rebuild().map(|built| sref = built);
                    } else if ch.n == 0 && diff.nadded == 0 && diff.nretired == 0 {
                        count_flipped_refresh();
                    } else {
                        count_patched_refresh();
                    }
                }
            }
            let _ = sift_rs_f2a_spm_free(then_pm);
            let _ = sift_rs_f2a_scope_meta_close(&mut old);
            rs.map(|()| sref)
        }
    }
}
