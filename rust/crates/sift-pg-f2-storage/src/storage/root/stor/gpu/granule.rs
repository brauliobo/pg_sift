use super::*;
#[allow(clippy::too_many_arguments)]
#[derive(Debug)]
pub struct SiftR3GpuLoadGranuleViewArgs<'a> {
    pub rel: &'a HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub gl: u32,
    pub expected_nrows: u32,
    pub chunks: *const c_int,
    pub nchunks: c_int,
    pub _load_cx: *mut HostMemCtx,
    pub view_out: *mut CGranuleView,
    pub nrows_ok_out: *mut bool,
    pub err: &'a mut SiftErrBuf,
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
    }: SiftR3GpuLoadGranuleViewArgs<'_>,
) -> SiftStatus {
    unsafe {
        *nrows_ok_out = false;
        let mut lg = <CLazyGranule as sift_pg_base::zero::FromZeros>::new_zeroed();
        let mut gd = <crate::f2::storage::abi::base::CGranuleDesc as sift_pg_base::zero::FromZeros>::new_zeroed();
        let st = sift_pg_base::guard::run_ffi(err, || {
            gd = part_read_gdesc(
                rel,
                sift_pg_col::host::types::OpenPart::borrow(part).map(crate::storage::abi::PartViewRef::from)?,
                gl,
            )?;
            Ok(())
        });
        if st != SiftStatus::Ok {
            return st;
        }
        let st = {
            sift_pg_base::guard::run_ffi(err, || {
                sift_r3_lazy_granule_open_desc(
                    sift_pg_col::host::types::PartReader::borrow(rel, part)?,
                    gl,
                    &gd,
                    &mut lg,
                )
            })
        };
        if st != SiftStatus::Ok {
            return st;
        }
        if u32::from(lg.gd.nrows) == expected_nrows {
            let st = {
                sift_pg_base::guard::run_ffi(err, || {
                    let chunks = sift_pg_base::guard::opt_slice(chunks, nchunks.max(0) as usize);
                    sift_r3_lazy_granule_load(rel, &mut lg, chunks).map(drop)
                })
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let st = {
                sift_pg_base::guard::run_ffi(err, || {
                    *view_out = sift_rs_granule_open_part(
                        sift_pg_col::host::types::PartReader::borrow(rel, part)?,
                        sift_pg_base::guard::opt_slice(lg.rec.cast::<u8>(), lg.gd.data_len as usize),
                        Some(&lg.gd),
                    )?;
                    Ok(())
                })
            };
            if st != SiftStatus::Ok {
                return st;
            }
            *nrows_ok_out = true;
        }
        SiftStatus::Ok
    }
}
