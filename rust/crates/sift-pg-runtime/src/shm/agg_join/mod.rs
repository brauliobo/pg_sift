use crate::shm::agg_join::ext::dg;
use crate::shm::agg_join::ext::pairs;
use crate::shm::agg_join::ext::rels;
use crate::shm::agg_join::ext::ro;
use crate::shm::agg_join::ext::seed;
pub use sift_pg_agg_abi::sys::shm_agg_join::PgExtCb;
pub mod exports;
pub mod ext;
pub(crate) mod pg;
use core::ffi::{c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::agg_join::host::JoinHost;
use sift_host::SiftError;
pub unsafe fn invoke_ext(
    cb: PgExtCb,
    ctx: *mut c_void,
    (op, a, b, c): (u32, u64, u64, c_int),
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
    out: &mut [u64; 4],
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let (n_u64, n_i32, n_u8) = (
        in_u64.len() as c_int,
        in_i32.len() as c_int,
        io_u8.len() as c_int,
    );
    let (in_u64, in_i32, io_u8, out) = (
        in_u64.as_ptr(),
        in_i32.as_ptr(),
        io_u8.as_mut_ptr(),
        out.as_mut_ptr(),
    );
    unsafe {
        cb(
            ctx, op, a, b, c, in_u64, n_u64, in_i32, n_i32, io_u8, n_u8, out, eb,
        )
    }
}
#[derive(Copy, Clone)]
pub(crate) enum JoinExtCtx {
    None,
    ForClauseC {
        fn_ptr: u64,
        arg: u64,
    },
    ForClauseRs {
        fn_ptr: fn(u64, *mut c_void) -> Result<bool, SiftError>,
        arg: *mut c_void,
    },
    PeriodPlaceRs {
        fn_ptr: fn(u64, u64, u64) -> Result<bool, SiftError>,
    },
}
pub(crate) const HOST: PgJoinHost = PgJoinHost {
    ctx: JoinExtCtx::None,
};
pub(crate) struct PgJoinHost {
    pub ctx: JoinExtCtx,
}
impl JoinHost for PgJoinHost {
    type Error = SiftError;
    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
        crate::shm::agg_join::pg::handle_pg(op, a, b, c)
    }
    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], Self::Error> {
        match op {
            121..=125 => rels::handle_rels_ext(op, a as usize as *mut c_void, b, c),
            160..=169 => {
                rels::handle_period_ext(self.ctx, op, a as usize as *mut c_void, b, c, in_u64)
            }
            180..=191 => pairs::handle_pairs_ext(
                op,
                a as usize as *mut c_void,
                b as usize as *mut c_void,
                c,
                in_u64,
            ),
            200..=212 => seed::handle_seed_ext(op, a as usize as *mut c_void, b, c, in_u64),
            220..=226 => rels::handle_td_ext(op, a, b, c, in_u64, in_i32, io_u8),
            240..=255 => ro::handle_ro_ext(op, a as usize as *mut c_void, b, c, in_u64),
            260..=269 => pairs::handle_jp_ext(op, a, b, c, in_u64, in_i32),
            280..=288 => dg::handle_dg_ext(op, a, b, c, in_u64, in_i32, io_u8),
            300..=307 => seed::handle_er_ext(
                op,
                a as usize as *mut c_void,
                b as usize as *mut c_void,
                c,
                in_u64,
                in_i32,
            ),
            _ => crate::shm::agg_join::pg::handle_shared_ext(
                self.ctx,
                op,
                a as usize as *mut c_void,
                b as usize as *mut c_void,
                c,
                in_u64,
                in_i32,
            ),
        }
    }
}
