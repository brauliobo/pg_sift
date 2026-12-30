pub(super) use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::am::relation_access::{
    NO_LOCK, cm_rel_info, sift_cpg_get_attnum, sift_cpg_rel_oid, sift_r3_proj_quote_ident,
};
use crate::leaves::access;
use crate::pg_prim::{sift_cpg_get_attname, sift_host_pg_mcxt_delete};
pub(super) use crate::scope::declaration::NOTICE_ELEVEL;
use crate::scope::declaration::read_spec;
pub(super) use crate::track::hear::{ACCESS_EXCLUSIVE_LOCK, SHARE_ROW_EXCLUSIVE_LOCK};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
use sift_pg_base::guard::host_out;
use sift_pg_base::host_result;
use std::format;
pub(super) unsafe fn sc_attnames2(
    relid: u32,
    a1: i16,
    a2: i16,
) -> Result<(*mut c_char, *mut c_char), SiftError> {
    unsafe {
        let m = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(relid, a1, o, eb)
        })?;
        let k = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_get_attname(relid, a2, o, eb)
        })?;
        Ok((m, k))
    }
}
pub(super) use crate::common::cstr_lossy;
pub(super) unsafe fn jstmt_str(
    rel: *mut HostRel,
    m: *const c_char,
    k: *const c_char,
    conc: bool,
) -> Result<std::string::String, SiftError> {
    unsafe {
        let qtbl = crate::am::relation_access::sift_r3_proj_source_qualname(sift_cpg_rel_oid(rel))?;
        let qm = sift_r3_proj_quote_ident(m)?;
        let qk = sift_r3_proj_quote_ident(k)?;
        let cstr = if conc { "CONCURRENTLY " } else { "" };
        Ok(format!(
            "CREATE INDEX {cstr}ON {} USING sift_col ({}, {}) WITH (track_changes = 'ctid')",
            cstr_lossy(qtbl),
            cstr_lossy(qm),
            cstr_lossy(qk)
        ))
    }
}
pub(super) unsafe fn resolve_tagatt_rs(
    owner: u32,
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<i16, SiftError> {
    unsafe {
        if !crate::am::tramps::sift_col_track_ctid(index) {
            return Ok(0);
        }
        let cx = crate::am::relation_access::create_cur_mcxt(c"sift scope journal tag")?;
        let att = {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            journal_tagatt(owner, heap, index)
        };
        host_result!(sift_host_pg_mcxt_delete(cx))?;
        att
    }
}
unsafe fn journal_tagatt(
    owner: u32,
    heap: *mut HostRel,
    index: *mut HostRel,
) -> Result<i16, SiftError> {
    unsafe {
        let (mut specs, mut fact, mut count) = (ptr::null_mut(), 0, 0);
        host_result!(super::ffi::sift_sc_owner_specs(
            owner, index, &mut fact, &mut count, &mut specs,
        ))?;
        let (mut att, n) = (0i16, count as usize);
        let hoid = sift_cpg_rel_oid(heap);
        let iinfo = cm_rel_info(index);
        let ik0 = *(iinfo.keys);
        for &s_ptr in sift_pg_base::guard::opt_slice(specs, n) {
            let sv0 = read_spec(s_ptr.cast(), 0);
            let nj = if sv0.has_joined { 3 } else { 1 };
            for j in 0..nj {
                let sv = read_spec(s_ptr.cast(), j);
                if sv.schema.is_null() && fact == 0 {
                    continue;
                }
                let ok_rel = host_out(0u64, |o, eb| {
                    access::sift_cm_relation_oid(
                        fact as u64,
                        (sv.schema as *mut u8).cast(),
                        (sv.name as *mut u8).cast(),
                        NO_LOCK as i64,
                        true,
                        o,
                        eb,
                    )
                })
                .is_ok_and(|oid| oid as u32 == hoid);
                if !ok_rel {
                    continue;
                }
                let a = sift_cpg_get_attnum(hoid, sv.a);
                let b = sift_cpg_get_attnum(hoid, sv.b);
                if a <= 0 || b <= 0 {
                    continue;
                }
                let (want0, want1) = if j == 2 { (b, a) } else { (a, b) };
                if ik0 != want0 {
                    continue;
                }
                let mut ic_res: i64 = want1 as i64;
                if host_result!(access::sift_cm_index_column(index.cast(), &mut ic_res)).is_ok()
                    && ic_res != 0
                {
                    att = want1;
                    break;
                }
            }
            if att != 0 {
                break;
            }
        }
        Ok(att)
    }
}
