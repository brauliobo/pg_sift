use crate::bm25::SiftAnalyzerConfig;
use crate::bm25::analyze::RsAnalyzer;
use crate::bm25::entry::misc_api::index_analyzer_config;
use crate::crt::host::leaf::op;
use crate::crt::host::pg;
use crate::crt::host::pg_err;
use crate::crt::host::pg_syms::NO_LOCK;
use crate::crt::host::{shm, sql_inspect};
use core::ffi::CStr;
use sift_host::SiftError;
use sift_pg_base::pg::SqlCall;
use sift_pg_base::pg::rel::OpenRel;
use sift_pg_base::pg::types::LockMode;
/// Which of PostgreSQL's two tries opens a relation.
#[derive(Clone, Copy)]
pub(crate) enum TryOpen {
    Relation,
    Index,
}
/// Opens a relation. With `busy` it does not wait for the lock, and says there that another session holds it.
pub(crate) fn inspect_try_open(
    open: TryOpen,
    relid: u32,
    lock: LockMode,
    mut busy: Option<&mut bool>,
) -> Result<Option<OpenRel>, SiftError> {
    let (oid, mode) = (u64::from(relid), i64::from(lock.as_raw()));
    // SAFETY: the calls take any object id, and the relation they give is owned with `lock`.
    unsafe {
        if let Some(busy) = busy.as_deref_mut() {
            *busy = !sift_pg_base::pg::guard(|| sift_pg_sys::pg::ConditionalLockRelationOid(relid, lock.as_raw()))?;
            if *busy {
                return Ok(None);
            }
        }
        let held = if busy.is_none() { mode } else { i64::from(NO_LOCK) };
        let rel = match open {
            TryOpen::Relation => pg::sift_crt_pg_try_relation(oid, held)?,
            TryOpen::Index => pg::sift_crt_pg_try_index(oid, held)?,
        };
        if busy.is_some() && rel.is_null() {
            pg::sift_crt_pg_unlock_oid(oid, mode)?;
        }
        Ok(OpenRel::from_raw(rel, lock))
    }
}
pub(crate) fn inspect_acl_mask(a_u0: u64, a_u1: u64) -> Result<(), SiftError> {
    unsafe {
        let heap = crate::crt::host::sql_inspect::heap_of_rel(a_u0 as u32);
        let ok = sift_pg_base::pg::guard(|| {
            sift_pg_sys::pg::pg_class_aclmask(
                heap,
                sift_pg_sys::pg::GetUserId(),
                a_u1,
                sift_pg_sys::pg::AclMaskHow::ACLMASK_ANY,
            )
        })?;
        if ok == 0 {
            pg::sift_crt_pg_access_denied(a_u0)?;
        }
        Ok(())
    }
}
pub(crate) fn index_analyzer_options(index: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    // SAFETY: the server checks the number, and the index stays open until its options are read.
    unsafe {
        let verified = pg::sift_crt_pg_must_exist(u64::from(index))?;
        let idx = op::open_index_lock(verified, LockMode::ACCESS_SHARE)?;
        let mut info_buf = [0u8; 80];
        pg::sift_crt_pg_relation_info(idx.as_ptr().cast(), info_buf.as_mut_ptr().cast());
        let relam = u32::from_ne_bytes([info_buf[12], info_buf[13], info_buf[14], info_buf[15]]);
        let sift_am = (*crate::crt::host::pg_syms::sift_catalog()).am;
        if relam != sift_am {
            let rname = CStr::from_bytes_until_nul(&info_buf[16..]).unwrap_or_default().to_string_lossy().into_owned();
            return Err(pg_err(
                crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE,
                &format!("\"{rname}\" is not a sift index"),
                None,
                None,
            ));
        }
        index_analyzer_config(&idx)
    }
}
pub(crate) fn tokenize_exec(call: &SqlCall<'_>) -> Result<(), SiftError> {
    let mut rows = call.rows()?;
    let Some(text) = call.text(0)? else { return Ok(()) };
    let of_index = match call.arg::<u32>(1) {
        None => SiftAnalyzerConfig::default(),
        Some(index) => tokenize_index(index)?,
    };
    let flag = |arg, of_index| call.arg(arg).unwrap_or(of_index);
    let mut config = SiftAnalyzerConfig::new(flag(3, of_index.case_fold), flag(4, of_index.accent_fold));
    match call.text(2)? {
        None => config.set_stemmer(of_index.stemmer_name()),
        Some(name) => config.set_stemmer(&name),
    }
    if call.is_null(1) && call.is_null(4) && config.text_search_config().is_some() {
        config.set_accent_fold(false);
    }
    config.set_keyword(of_index.keyword);
    let analyzer = RsAnalyzer::open(config)?;
    let (mut byte, mut chr) = (0, 0);
    // SAFETY: the offsets of a token are inside the text, and the values are made for their columns.
    unsafe {
        for token in analyzer.tokens(&text)? {
            chr += sift_pg_sys::pg::pg_mbstrlen_with_len(text[byte..].as_ptr().cast(), (token.start - byte) as i32);
            let start_chr = chr;
            let length = (token.end - token.start) as i32;
            chr += sift_pg_sys::pg::pg_mbstrlen_with_len(text[token.start..].as_ptr().cast(), length);
            byte = token.end;
            let term = pg::sift_crt_pg_text_len(token.term.as_ptr().cast(), token.term.len() as u64)?;
            rows.put(&[term, token.pos as usize, start_chr as usize, chr as usize], &[false; 4])?;
        }
    }
    Ok(())
}
fn tokenize_index(index: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    // SAFETY: the server checks the number of the index.
    unsafe {
        let verified = pg::sift_crt_pg_must_exist(u64::from(index))?;
        if !sql_inspect::may_inspect_rel_inner(verified)? {
            let select_or_maintain: u64 = (1 << 1) | (1 << 14);
            inspect_acl_mask(u64::from(index), select_or_maintain)?;
        }
    }
    index_analyzer_options(index)
}

pub(crate) fn shm_test_epoch_leave(a_u0: u64) -> Result<(), SiftError> {
    let rel = crate::crt::host::open_relation(a_u0 as u32, LockMode::ACCESS_SHARE)?;
    // SAFETY: the relation stays open through the call.
    unsafe { shm::sift_struct_epoch_leave(rel.as_ptr()) };
    Ok(())
}
