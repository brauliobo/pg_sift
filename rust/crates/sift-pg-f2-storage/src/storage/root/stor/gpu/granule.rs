use super::*;
#[allow(clippy::too_many_arguments)]
#[derive(Debug)]
pub struct SiftR3GpuLoadGranuleViewArgs {
    pub rel: *mut HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub gl: u32,
    pub expected_nrows: u32,
    pub chunks: *const c_int,
    pub nchunks: c_int,
    pub _load_cx: *mut HostMemCtx,
    pub view_out: *mut CGranuleView,
    pub nrows_ok_out: *mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_gpu_load_granule_view(
    SiftR3GpuLoadGranuleViewArgs {
        rel,
        part,
        gl,
        expected_nrows,
        chunks,
        nchunks,
        _load_cx,
        view_out,
        nrows_ok_out,
        err,
    }: SiftR3GpuLoadGranuleViewArgs,
) -> SiftStatus {
    unsafe {
        {
            *nrows_ok_out = false
        };
        let mut lg = { core::mem::zeroed::<CLazyGranule>() };
        let mut gd = { core::mem::zeroed::<crate::f2::storage::abi::base::CGranuleDesc>() };
        let st = {
            sift_pg_base::guard::run_ffi(err, || sift_r3_part_read_gdesc(rel, part, gl, &mut gd))
        };
        if st != SiftStatus::Ok {
            return st;
        }
        let st = {
            sift_pg_base::guard::run_ffi(err, || {
                sift_r3_lazy_granule_open_desc(rel, part, gl, &gd, &mut lg)
            })
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if u32::from(lg.gd.nrows) == expected_nrows {
            let mut bytes: u64 = 0;
            let st = {
                sift_pg_base::guard::run_ffi(err, || {
                    sift_r3_lazy_granule_load(rel, &mut lg, chunks, nchunks, &mut bytes)
                })
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = {
                sift_pg_base::guard::run_ffi(err, || {
                    sift_rs_granule_open_part(
                        rel,
                        part,
                        lg.rec,
                        lg.gd.data_len,
                        &raw const lg.gd,
                        view_out,
                    )
                })
            };
            if st != SiftStatus::Ok {
                return st;
            }
            {
                *nrows_ok_out = true
            };
        }
        SiftStatus::Ok
    }
}
