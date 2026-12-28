use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftConnStampC, sift_r3_mcxt_current};
use crate::common::host_out;
use crate::conn::{
    ConnChangedImplArgs, SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnKeysC, conn_changed_impl,
    sift_conn_keys_free,
};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl, sift_r3_dir_segs};
use crate::seg::core_exports::sift_rs_col_dir_read;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
const FILL_SCAN_NS_PER_PARENT_ROW: f64 = 130.0;
const FILL_PROBE_NS_PER_KEY: f64 = 3500.0;
use crate::conn::pg::dispatch::sift_r3_scope_maint_work_mem_kb;
use crate::conn::pg::walk::{sift_r3_conn_stamp_inserted_since, sift_r3_conn_wbuf_rows};
unsafe extern "C" {
    #[cfg(feature = "testing")]
    static sift_test_conn_fill: c_int;
    static sift_col_connect_refresh_pct: c_int;
}
pub fn sift_fill_list_limit() -> usize {
    (sift_r3_scope_maint_work_mem_kb()) * 1024 / 8
}
pub fn sift_conn_probe_cheaper_than(rows: u64, read_ns: f64) -> bool {
    #[cfg(feature = "testing")]
    {
        let mode = unsafe { sift_test_conn_fill };
        if mode != 0 {
            return mode == 2;
        }
    }
    (rows as f64) * FILL_PROBE_NS_PER_KEY < read_ns
}
pub fn sift_conn_probe_cheaper(rows: u64, parent_rows: f64) -> bool {
    sift_conn_probe_cheaper_than(rows, parent_rows * FILL_SCAN_NS_PER_PARENT_ROW)
}
#[derive(Debug)]
pub struct SiftRsConnStaleOneArgs<'a0, 'a1> {
    pub heap: *mut sift_abi::HostRel,
    pub pindex: *mut c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub now_lineage: u64,
    pub horizon: u32,
    pub rows: f64,
    pub st: &'a0 SiftConnStampC,
    pub stale_out: &'a1 mut bool,
}
pub unsafe fn sift_rs_conn_stale_one(
    SiftRsConnStaleOneArgs {
        heap,
        pindex,
        snap,
        now_lineage,
        horizon,
        rows,
        st,
        stale_out,
    }: SiftRsConnStaleOneArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = *st;
        if sr.lineage != now_lineage {
            *stale_out = true;
            return Ok(());
        }
        let pct = sift_col_connect_refresh_pct;
        let (limit, mut keys) = (rows * f64::from(pct) / 100.0, SiftConnKeysC::default());
        let why = conn_changed_impl(ConnChangedImplArgs {
            heap,
            index: pindex.cast(),
            stamp: &sr,
            snap,
            cap: limit.max(1.0) as u32,
            adds: false,
            mode: 2,
            tags: ptr::null_mut(),
            out: &mut keys,
        })?;
        if why != SIFT_CONN_OK {
            *stale_out = true;
            return Ok(());
        }
        let mut inserted = 0u64;
        let ins = if (sr.reserved & SIFT_CONN_STAMP_CLEAN) == 0
            && sift_r3_conn_stamp_inserted_since(&sr, horizon, &mut inserted)
        {
            inserted.saturating_sub(keys.nkept)
        } else {
            0
        };
        let changed = u64::from(keys.n) + ins;
        sift_conn_keys_free(&mut keys);
        *stale_out = (changed as f64) >= limit;
        Ok(())
    }
}
pub unsafe fn sift_rs_conn_found_proof(
    index: *mut sift_abi::HostRel,
    c: c_int,
    oldest: *mut SiftConnStampC,
    clean: *mut bool,
    why_out: *mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dir: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            sift_rs_col_dir_read(index, 0, false, ptr::null(), output, err)
        })?;
        *oldest = SiftConnStampC::default();
        *clean = true;
        let mut nsegs: c_int = 0;
        let segs = sift_r3_dir_segs(dir.cast(), &mut nsegs);
        let n = nsegs.max(0) as usize;
        for i in 0..n {
            let (mut is_wbuf, mut rows) = (false, 0u64);
            sift_r3_conn_wbuf_rows(index, segs.add(i), &mut is_wbuf, &mut rows)?;
            if is_wbuf && rows > 0 {
                *why_out = c"write buffer".as_ptr();
                return Ok(());
            }
        }
        let cur = sift_r3_mcxt_current();
        let (mut old_st, mut all_clean) = (SiftConnStampC::default(), true);
        let mut why: *const c_char = ptr::null();
        for e in sift_pg_base::guard::opt_slice(segs, n) {
            if e.kind != SIFT_SEG_IMMUTABLE {
                continue;
            }
            let seg: *mut SiftColSegmentC = cseg_open_impl(index, e, cur)?;
            let st = if c < (*seg).nconn {
                (*seg).conn[c as usize]
            } else {
                SiftConnStampC::default()
            };
            cseg_close_impl(seg)?;
            all_clean &= (st.reserved & SIFT_CONN_STAMP_CLEAN) != 0;
            if st.lineage == 0 {
                why = c"segment without stamp".as_ptr();
                break;
            } else if old_st.lineage != 0 && old_st.lineage != st.lineage {
                why = c"stamps of two journals".as_ptr();
                break;
            } else if old_st.lineage == 0 || (st.xmin.wrapping_sub(old_st.xmin) as i32) < 0 {
                old_st = st;
            }
        }
        *oldest = old_st;
        *clean = all_clean;
        *why_out = if !why.is_null() {
            why
        } else if old_st.lineage == 0 {
            c"no segment".as_ptr()
        } else {
            ptr::null()
        };
        Ok(())
    }
}
