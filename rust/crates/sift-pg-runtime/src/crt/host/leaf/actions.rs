use crate::bm25::SiftAnalyzerConfig;
use crate::bm25::analyze::RsAnalyzer;
use crate::bm25::entry::misc_api::index_analyzer_config;
use crate::crt::host::leaf::op;
use crate::crt::host::pg;
use crate::crt::host::pg_syms::{ACCESS_SHARE_LOCK, NO_LOCK, relation_close};
use crate::crt::host::{ERRCODE_TRIGGER_VIOLATED, pg_err};
use crate::crt::host::{shm, sql_inspect};
use crate::root::filter;
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::pg::SqlCall;
pub(crate) unsafe fn inspect_acl_mask(a_u0: u64, a_u1: u64) -> Result<(), SiftError> {
    unsafe {
        let heap = crate::crt::host::sql_inspect::heap_of_rel(a_u0 as u32);
        let ok = pg::sift_crt_pg_acl_mask(u64::from(heap), a_u1)?;
        if ok == 0 {
            pg::sift_crt_pg_access_denied(a_u0)?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn inspect_open_target(a_u0: u64, a_u1: u64, a_i0: i64) -> Result<*mut sift_abi::HostRel, SiftError> {
    unsafe {
        let (relid, any_of, lock) = (a_u0 as u32, a_u1 as u32, a_i0 as i32);
        let verified = pg::sift_crt_pg_must_exist(u64::from(relid))?;
        inspect_acl_mask(u64::from(verified), u64::from(any_of))?;
        let rel = pg::sift_crt_pg_open_relation(u64::from(verified), i64::from(lock))?;
        if let Err(e) = inspect_acl_mask(u64::from(verified), u64::from(any_of)) {
            relation_close(rel.cast(), lock);
            return Err(e);
        }
        Ok(rel)
    }
}
pub(crate) unsafe fn inspect_try_open(
    open: unsafe fn(u64, i64) -> Result<*mut sift_abi::HostRel, SiftError>,
    a_p0: *mut c_void,
    a_u0: u64,
    a_i0: i64,
) -> Result<*mut sift_abi::HostRel, SiftError> {
    unsafe {
        let (relid, lock, busy) = (a_u0 as u32, a_i0 as i32, a_p0.cast::<bool>());
        if !busy.is_null() {
            *busy = false;
            let got = pg::sift_crt_pg_try_lock_oid(u64::from(relid), i64::from(lock))?;
            if got == 0 {
                *busy = true;
                return Ok(ptr::null_mut());
            }
        }
        let mode = if busy.is_null() { lock } else { NO_LOCK };
        let rel = open(u64::from(relid), i64::from(mode))?;
        if !busy.is_null() && rel.is_null() {
            pg::sift_crt_pg_unlock_oid(a_u0, a_i0)?;
        }
        Ok(rel)
    }
}
pub(crate) unsafe fn inspect_expect_lookup(a_u0: u64) -> Result<(*mut u8, *mut u8, u64, u64, u64), SiftError> {
    unsafe {
        let (mut p0, mut p1) = (ptr::null_mut(), ptr::null_mut());
        let (mut u0, mut u1) = (a_u0, 0u64);
        let ret = pg::sift_crt_pg_inspect_target(u0, &mut p0, &mut p1, &mut u0, &mut u1)?;
        Ok((p0.cast(), p1.cast(), ret, u0, u1))
    }
}
pub(crate) unsafe fn inspect_cat_trig_chk(a_p0: *mut u8, a_p1: *mut u8, a_p2: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let fn_name = crate::crt::cstr_or_empty(a_p1.cast());
        let catalog = crate::crt::cstr_or_empty(a_p2.cast());
        let code = pg::sift_crt_pg_check_trigger(a_p0.cast(), a_p2.cast())?;
        match code {
            1 => Err(pg_err(
                ERRCODE_TRIGGER_VIOLATED,
                &std::format!("{fn_name} is a BEFORE ROW trigger function"),
                None,
                None,
            )),
            2 => Err(pg_err(ERRCODE_TRIGGER_VIOLATED, &std::format!("{fn_name}: only valid on {catalog}"), None, None)),
            _ => Ok(()),
        }
    }
}
pub(crate) fn index_analyzer_options(index: u32) -> Result<SiftAnalyzerConfig, SiftError> {
    // SAFETY: the server checks the number, and the index stays open until its options are read.
    unsafe {
        let verified = pg::sift_crt_pg_must_exist(u64::from(index))?;
        let idx = op::open_index_lock(verified, ACCESS_SHARE_LOCK)?;
        let mut info_buf = [0u8; 80];
        pg::sift_crt_pg_relation_info(idx.cast_const().cast(), info_buf.as_mut_ptr().cast());
        let relam = u32::from_ne_bytes([info_buf[12], info_buf[13], info_buf[14], info_buf[15]]);
        let sift_am = (*crate::crt::host::pg_syms::sift_catalog()).am;
        if relam != sift_am {
            let rname = CStr::from_ptr(info_buf.as_ptr().add(16).cast()).to_string_lossy().into_owned();
            crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
            return Err(pg_err(
                crate::crt::host::ERRCODE_WRONG_OBJECT_TYPE,
                &format!("\"{rname}\" is not a sift index"),
                None,
                None,
            ));
        }
        let res = index_analyzer_config(idx.cast());
        crate::crt::host::pg_syms::index_close(idx.cast(), ACCESS_SHARE_LOCK);
        res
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
pub(crate) unsafe fn filter_build(a_p0: *mut u8, a_p1: *mut u8, a_u0: u64) -> Result<(), SiftError> {
    unsafe {
        let (f, tbm, maxbytes) = (a_p0, a_p1, a_u0);
        let it = pg::sift_crt_pg_tbm_begin(tbm.cast())?;
        let (mut blk, mut lossy, mut offs, mut noffs) = (0u32, false, [0u16; 291], 0i32);
        loop {
            let res = pg::sift_crt_pg_tbm_next(
                it.cast(),
                (&raw mut blk).cast(),
                (&raw mut lossy).cast(),
                offs.as_mut_ptr().cast(),
                (&raw mut noffs).cast(),
            );
            match res {
                Ok(0) => {
                    let _ = pg::sift_crt_pg_tbm_end(it.cast());
                    return Ok(());
                }
                Err(e) => {
                    let _ = pg::sift_crt_pg_tbm_end(it.cast());
                    return Err(e);
                }
                Ok(_) => {}
            }
            filter::sift_rs_filter_add_tbm_page(f.cast(), blk, lossy, offs.as_ptr(), noffs, maxbytes);
        }
    }
}

pub(crate) unsafe fn shm_test_epoch_leave(a_u0: u64) -> Result<(), SiftError> {
    unsafe {
        let rel = crate::crt::host::open_relation(a_u0 as u32, ACCESS_SHARE_LOCK)?;
        shm::sift_struct_epoch_leave(rel.cast());
        relation_close(rel.cast(), ACCESS_SHARE_LOCK);
        Ok(())
    }
}
