use core::ffi::{c_char, c_int};
use sift_abi::{HostCallInfo, HostRel, SiftErrBuf, SiftStatus};

pub(in super::super) fn sift_pg_scope_test_direct_function_call1(
    p_1: &c_char,
    u_2: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let datum = sift_pg_base::pg::guard(|| {
                let mut typinput = 0u32;
                let mut typioparam = 0u32;
                sift_pg_sys::pg::getTypeInputInfo(sift_pg_sys::pg::JSONBOID, &mut typinput, &mut typioparam);
                sift_pg_sys::pg::OidInputFunctionCall(typinput, core::ptr::from_ref(p_1).cast_mut(), typioparam, -1)
            })?;
            *u_2 = datum as u64;
            Ok(())
        })
    }
}

pub(in super::super) fn sift_pg_scope_test_partition_compact_opts(
    fc: &mut HostCallInfo,
    rel: &HostRel,
    u_1: u64,
    u_2: &mut u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    use sift_abi::format::SIFT_BOUND_BYTES;
    use sift_pg_base::abi::consts::SHARE_UPDATE_EXCLUSIVE_LOCK;
    use sift_pg_base::pg::sql_call::CallArgs;
    use sift_pg_f2_storage::storage::abi::consts::SIFT_COMPACT_TRY_JOIN;
    use sift_pg_f2_storage::storage::compact::runner::compact_api::sift_partition_compact_opts;
    use sift_pg_f2_storage::storage::part::prune::sift_f2_rel_cut;
    use sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel;
    use sift_pg_f2_storage_maint::storage::test_sql::common_capi::{f2t_arg_bound, f2t_arg_gens};
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            if fc.args().is_null(1) {
                return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::InvalidParam {
                    msg: "sift: part_id must not be null".into(),
                }));
            }
            let p_1 = rel.as_ptr();
            let ok = sift_pg_base::pg::guard(|| {
                let mut ng: c_int = 0;
                let gens = f2t_arg_gens(Some(fc), 3, Some(&mut ng));
                let mut lo = [0u8; SIFT_BOUND_BYTES];
                let bound = f2t_arg_bound(Some(fc), 2, Some(&mut lo));
                let f = sift_f2_rel(p_1);
                let spec = &raw const (*f).spec;
                let cut = sift_f2_rel_cut(f.cast());
                let horizon = (sift_pg_f2_storage::host::bindings().crt.sift_horizon)(p_1).value;
                let mut res = sift_pg_base::zero::FromZeros::new_zeroed();
                let compacted = sift_partition_compact_opts(
                    p_1,
                    u_1,
                    bound,
                    gens,
                    ng,
                    spec.cast(),
                    core::ptr::read((&raw const cut).cast()),
                    horizon,
                    SIFT_COMPACT_TRY_JOIN,
                    false,
                    false,
                    true,
                    &raw mut res,
                );
                sift_pg_sys::pg::pfree(gens.cast());
                sift_pg_base::pg::externs::relation_close(p_1.cast(), SHARE_UPDATE_EXCLUSIVE_LOCK);
                compacted
            })?;
            *u_2 = u64::from(ok);
            Ok(())
        })
    }
}
