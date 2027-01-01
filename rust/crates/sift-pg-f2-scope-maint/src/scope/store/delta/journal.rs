use crate::cube::abi::SiftScopeMetaC;
use crate::scope::store::dj_rt::{
    attach_journal, commit_journal, journal_base, journal_len, read_journal_bytes, sift_f2b_hook_dj_verify_finish,
};
use crate::scope::store::{INVALID_BLOCK_NUMBER, MAX_ALLOC_SIZE};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_scope_store::delta_journal::{
    SIFT_SCOPE_DJ_HDR_LEN, SIFT_SCOPE_DJ_LZ4, SIFT_SCOPE_DJ_MAX_RAW_BYTES, SIFT_SCOPE_DJ_ZSTD, ScopeDeltaJournalHeader,
};
use sift_f2_wire::page::crc32c;
use sift_host::SiftError;
use sift_pg_base::colz;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
pub(crate) fn journal_header(
    rel: Option<&HostRel>,
    part: &sift_pg_col::host::types::CSiftPart,
) -> Result<Option<ScopeDeltaJournalHeader>, SiftError> {
    unsafe {
        let Some(len) = journal_len(part).filter(|&len| len >= SIFT_SCOPE_DJ_HDR_LEN as u64) else {
            return Ok(None);
        };
        let mut bytes = [0; SIFT_SCOPE_DJ_HDR_LEN];
        read_journal_bytes(rel, part, 0, &mut bytes)?;
        Ok(ScopeDeltaJournalHeader::decode(&bytes, len).filter(|h| h.raw_len as usize <= MAX_ALLOC_SIZE))
    }
}
unsafe fn journal_payload<'a>(
    cx: McxtRef<'a>,
    rel: Option<&HostRel>,
    part: &sift_pg_col::host::types::CSiftPart,
    hdr: &ScopeDeltaJournalHeader,
) -> Result<Option<PgSlice<'a, u8>>, SiftError> {
    unsafe {
        if hdr.raw_len as usize > PG_MAX_ALLOC_SIZE as usize {
            return Ok(None);
        }
        let mut raw = cx.zeroed_slice::<u8>(hdr.raw_len as usize)?;
        let offset = SIFT_SCOPE_DJ_HDR_LEN as u64;
        if hdr.flags & (SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD) != 0 {
            let alg = if hdr.flags & SIFT_SCOPE_DJ_ZSTD != 0 { SIFT_CC_ALG_ZSTD } else { SIFT_CC_ALG_LZ4 };
            let mut compressed = cx.zeroed_slice::<u8>(hdr.comp_len as usize)?;
            read_journal_bytes(rel, part, offset, &mut compressed)?;
            crate::scope::store::chunk::tree_read::sift_f2b_hook_colz_require(
                i32::from(alg),
                c"scope delta journal".as_ptr(),
            )?;
            if colz::decompress(alg, &compressed, &mut raw).is_err() {
                return Ok(None);
            }
        } else {
            if hdr.comp_len != hdr.raw_len {
                return Ok(None);
            }
            read_journal_bytes(rel, part, offset, &mut raw)?;
        }
        Ok((crc32c(&raw) == hdr.crc32c).then_some(raw))
    }
}
pub(crate) unsafe fn open_journal(
    rel: Option<&HostRel>,
    part: &sift_pg_col::host::types::CSiftPart,
    meta: &mut SiftScopeMetaC,
    flags: u32,
) -> Result<bool, SiftError> {
    let Some(hdr) = journal_header(rel, part)? else { return Ok(false) };
    let Some(raw) = (unsafe { journal_payload(McxtRef::from_raw(ptr::null_mut()), rel, part, &hdr)? }) else {
        return Ok(false);
    };
    unsafe { attach_journal(rel, &hdr, raw, meta, flags) }
}
pub(crate) unsafe fn verify_journal(
    rel: &HostRel,
    part: &sift_pg_col::host::types::CSiftPart,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(hdr) = journal_header(Some(rel), part)? else {
            return crate::scope::store::pg_leaf::sift_pg_seg_corrupt(
                rel.as_ptr(),
                part.hdr().part_gen,
                c"Invalid scope delta journal header.".as_ptr(),
            );
        };
        let Some(raw) = journal_payload(McxtRef::from_raw(ptr::null_mut()), Some(rel), part, &hdr)? else {
            return crate::scope::store::pg_leaf::sift_pg_seg_corrupt(
                rel.as_ptr(),
                part.hdr().part_gen,
                c"Damaged scope delta journal payload.".as_ptr(),
            );
        };
        sift_f2b_hook_dj_verify_finish(rel, part.hdr().part_gen, &hdr, raw)
    }
}
pub(crate) unsafe fn write_journal(
    storage: &crate::scope::store::types::CScopeStorageFull,
    ord: i32,
    old: &crate::cube::abi::SiftScopeMetaC,
    raw: &[u8],
    total_nkeys: u32,
    ref_out: &mut sift_abi::ffi::CSiftManifestScopeRef,
    summary: Option<&mut sift_pg_base::abi::sift_types::CSiftPartDesc>,
    started: u64,
) -> Result<bool, SiftError> {
    unsafe {
        if raw.is_empty() || raw.len() as u64 > SIFT_SCOPE_DJ_MAX_RAW_BYTES {
            return Ok(false);
        }
        let Some((base_gen, base_blk, base_nbytes64)) = journal_base(old) else { return Ok(false) };
        if base_blk == INVALID_BLOCK_NUMBER || base_gen == 0 {
            return Ok(false);
        }
        let mut comp_vec: Vec<u8> = Vec::new();
        let mut comp_flag = 0u16;
        let has_zstd = colz::available(SIFT_CC_ALG_ZSTD);
        let has_lz4 = !has_zstd && colz::available(SIFT_CC_ALG_LZ4);
        if has_zstd || has_lz4 {
            let (alg, flag) =
                if has_zstd { (SIFT_CC_ALG_ZSTD, SIFT_SCOPE_DJ_ZSTD) } else { (SIFT_CC_ALG_LZ4, SIFT_SCOPE_DJ_LZ4) };
            let cap = colz::bound(alg, raw.len());
            let mut tmp = vec![0u8; cap.max(1)];
            if let Some(len) = colz::shrink(alg, if has_zstd { 3 } else { 9 }, raw, &mut tmp) {
                tmp.truncate(len);
                comp_vec = tmp;
                comp_flag = flag;
            }
        }
        let payload: &[u8] = if comp_flag != 0 { &comp_vec } else { raw };
        let Some(hdr) = ScopeDeltaJournalHeader::build(
            base_gen,
            base_blk,
            base_nbytes64,
            0,
            raw.len() as u32,
            payload.len() as u32,
            comp_flag,
            crc32c(raw),
        ) else {
            return Ok(false);
        };
        let mut buf = Vec::with_capacity(hdr.total_delta_bytes as usize);
        buf.extend_from_slice(&hdr.encode());
        buf.extend_from_slice(payload);
        commit_journal(storage, ord, &buf, total_nkeys, ref_out, summary, started)?;
        Ok(true)
    }
}
