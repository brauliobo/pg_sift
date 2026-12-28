use crate::shm::agg_join::ext::dg;
use crate::shm::agg_join::ext::pairs;
use crate::shm::agg_join::ext::rels;
use crate::shm::agg_join::ext::ro;
use crate::shm::agg_join::ext::seed;
pub use sift_pg_agg_abi::sys::shm_agg_join::PgExtCb;
pub mod exports;
pub mod ext;
pub(crate) mod pg;
use core::ffi::c_int;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_col_api::agg_join::host::JoinHost;
use sift_host::SiftError;
pub unsafe fn invoke_ext(
    cb: PgExtCb,
    ctx: *mut u8,
    (op, a, b, c): (u32, u64, u64, c_int),
    in_u64: &[u64],
    in_i32: &[i32],
    io_u8: &mut [u8],
    out: &mut [u64; 4],
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let (n_u64, n_i32, n_u8) = (in_u64.len() as i32, in_i32.len() as i32, io_u8.len() as i32);
    let (in_u64, in_i32, io_u8, out) = (
        in_u64.as_ptr(),
        in_i32.as_ptr(),
        io_u8.as_mut_ptr(),
        out.as_mut_ptr(),
    );
    unsafe {
        cb(
            ctx.cast(),
            op,
            a,
            b,
            c,
            in_u64,
            n_u64,
            in_i32,
            n_i32,
            io_u8,
            n_u8,
            out,
            eb,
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
        fn_ptr: fn(u64, *mut sift_abi::PgNode) -> Result<bool, SiftError>,
        arg: *mut sift_abi::PgNode,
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
    #[inline]
    fn bms_read(&self, bms_ptr: u64) -> Result<sift_col_api::agg_join::host::RelSet, Self::Error> {
        if bms_ptr == 0 {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: `bms_ptr` is a live PostgreSQL `Bitmapset` passed by the planner.
        let words = unsafe { sift_pg_sys::pg_bitmap_words(bms_ptr as usize as *const _) };
        Ok(sift_col_api::agg_join::host::RelSet::from_words(words))
    }
    #[inline]
    fn list_len(&self, list_ptr: u64) -> Result<usize, Self::Error> {
        if list_ptr == 0 {
            return Ok(0);
        }
        // SAFETY: `list_ptr` is a live PostgreSQL `List`.
        Ok(unsafe { sift_pg_sys::pg_list_len(list_ptr as usize as *const _) })
    }
    #[inline]
    fn list_ptrs(&self, list_ptr: u64) -> Result<sift_host::StackVec<u64, 16>, Self::Error> {
        if list_ptr == 0 {
            return Ok(sift_host::StackVec::new());
        }
        // SAFETY: `list_ptr` is a live PostgreSQL pointer `List`.
        let slice = unsafe {
            let len = sift_pg_sys::pg_list_len(list_ptr as usize as *const _);
            if len == 0 {
                &[]
            } else {
                let elems = sift_pg_sys::pg_list_elements(list_ptr as usize as *const _);
                core::slice::from_raw_parts(elems.cast::<u64>(), len)
            }
        };
        Ok(sift_host::StackVec::from_slice(slice))
    }
    #[inline]
    fn list_oids(&self, list_ptr: u64) -> Result<Vec<u32>, Self::Error> {
        if list_ptr == 0 {
            return Ok(Vec::new());
        }
        // SAFETY: `list_ptr` is a live PostgreSQL OID/int `List`.
        let len = unsafe { sift_pg_sys::pg_list_len(list_ptr as usize as *const _) };
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let v = unsafe {
                sift_pg_sys::pg_list_nth_cell(list_ptr as usize as *const _, i)
                    .map_or(0, |cell| sift_pg_sys::pg_cell_int(cell) as u32)
            };
            out.push(v);
        }
        Ok(out)
    }
    #[inline]
    fn pg_equal(&self, a: u64, b: u64) -> Result<bool, Self::Error> {
        if a == b {
            return Ok(true);
        }
        if a == 0 || b == 0 {
            return Ok(false);
        }
        Ok(sift_pg_agg_plan::plan::host::join::equal(
            (a as usize as *mut u8).cast(),
            (b as usize as *mut u8).cast(),
        )? != 0)
    }
    #[inline]
    fn node_tag(&self, node: u64) -> Result<u32, Self::Error> {
        if node == 0 {
            return Ok(0);
        }
        Ok(
            sift_pg_agg_plan::plan::host::join::node_kind((node as usize as *mut u8).cast())?[0]
                as u32,
        )
    }
    #[inline]
    fn path_rels(&self, path: u64) -> Result<sift_col_api::agg_join::host::RelSet, Self::Error> {
        if path == 0 {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: `path` is a live PostgreSQL `Path`.
        let par = unsafe { sift_pg_sys::pg_path_parent(path as usize as *const _) };
        if par.is_null() {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: `par` is a live PostgreSQL `RelOptInfo`.
        let bms = unsafe {
            if matches!(sift_pg_sys::pg_relopt_reloptkind(par), 2 | 3) {
                sift_pg_sys::pg_relopt_top_parent_relids(par)
            } else {
                sift_pg_sys::pg_relopt_relids(par)
            }
        };
        if bms.is_null() {
            return Ok(sift_col_api::agg_join::host::RelSet::empty());
        }
        // SAFETY: `bms` is a live PostgreSQL `Bitmapset`.
        let words = unsafe { sift_pg_sys::pg_bitmap_words(bms.cast()) };
        Ok(sift_col_api::agg_join::host::RelSet::from_words(words))
    }
    #[inline]
    fn path_whole_input(&self, path: u64) -> Result<u64, Self::Error> {
        if path == 0 {
            return Ok(0);
        }
        Ok(sift_pg_agg_plan::plan::host::join::subpath((path as usize as *mut u8).cast(), 0)?[0])
    }
    #[inline]
    fn path_info(&self, path: u64) -> Result<sift_col_api::agg_join::host::PathInfo, Self::Error> {
        if path == 0 {
            return Ok(sift_col_api::agg_join::host::PathInfo::default());
        }
        let p = path as usize as *const u8;
        let (code, sub, scan) =
            sift_pg_agg_plan::plan::host::join::complex::jpg_path_tag_and_sub(p.cast());
        // SAFETY: `p` is a live PostgreSQL `Path`.
        let (pi, par, ps, pa, pk) = unsafe {
            (
                sift_pg_agg_plan::plan::join::pg::u64_p(sift_pg_sys::pg_path_param(p.cast())),
                sift_pg_sys::pg_path_parent(p.cast()),
                sift_pg_sys::pg_path_safe(p.cast()),
                sift_pg_sys::pg_path_aware(p.cast()),
                sift_pg_sys::pg_path_keys(p.cast()),
            )
        };
        let rok = if par.is_null() {
            99
        } else {
            // SAFETY: `par` is a live PostgreSQL `RelOptInfo`.
            unsafe { sift_pg_sys::pg_relopt_reloptkind(par) }
        };
        Ok(sift_col_api::agg_join::host::PathInfo {
            tag: (code & 0xff) as u32,
            is_scan: scan,
            has_param_info: pi != 0,
            is_upper_rel: !par.is_null() && (rok == 4 || rok == 5),
            parallel_safe: ps,
            parallel_aware: pa,
            has_pathkeys: !pk.is_null(),
            parent_baserel: rok == 0,
            parent_other_member: rok == 2,
            subpath_or_list: sub,
            parent: sift_pg_agg_plan::plan::join::pg::u64_p(par),
            param_info: pi,
        })
    }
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
            121..=125 => rels::handle_rels_ext(op, a as usize as *mut u8, b, c),
            160..=169 => rels::handle_period_ext(self.ctx, op, a as usize as *mut u8, b, c, in_u64),
            180..=191 => {
                pairs::handle_pairs_ext(op, a as usize as *mut u8, b as usize as *mut u8, c, in_u64)
            }
            200..=212 => seed::handle_seed_ext(op, a as usize as *mut u8, b, c, in_u64),
            220..=226 => rels::handle_td_ext(op, a, b, c, in_u64, in_i32, io_u8),
            240..=255 => ro::handle_ro_ext(op, a as usize as *mut u8, b, c, in_u64),
            260..=269 => pairs::handle_jp_ext(op, a, b, c, in_u64, in_i32),
            280..=288 => dg::handle_dg_ext(op, a, b, c, in_u64, in_i32, io_u8),
            300..=307 => seed::handle_er_ext(
                op,
                a as usize as *mut u8,
                b as usize as *mut u8,
                c,
                in_u64,
                in_i32,
            ),
            _ => crate::shm::agg_join::pg::handle_shared_ext(
                self.ctx,
                op,
                (a as usize as *mut u8).cast(),
                (b as usize as *mut u8).cast(),
                c,
                in_u64,
                in_i32,
            ),
        }
    }
}
