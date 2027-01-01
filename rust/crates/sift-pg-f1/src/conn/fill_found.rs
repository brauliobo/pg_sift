use crate::abi::bm::{SIFT_SEG_IMMUTABLE, SiftConnStampC, sift_r3_mcxt_current};
use crate::common::host_out;
use crate::conn::pg::dispatch::StaleParent;
use crate::conn::{SIFT_CONN_OK, SIFT_CONN_STAMP_CLEAN, SiftConnKeysC, conn_changed_impl, sift_conn_keys_free};
use crate::seg::SiftColSegmentC;
use crate::seg::core::{cseg_close_impl, cseg_open_impl, sift_r3_dir_segs};
use crate::seg::core_exports::sift_rs_col_dir_read;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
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
/// Whether the keys of `parent` that changed since `stamp` are more than the share that a refresh waits for.
///
/// # Safety
/// The relations of `parent` are open, and `snap` is a live snapshot.
pub(crate) unsafe fn parent_outdates(
    parent: &StaleParent,
    snap: Option<&sift_abi::HostSnap>,
    stamp: &SiftConnStampC,
) -> Result<bool, SiftError> {
    unsafe {
        if stamp.lineage != parent.lineage {
            return Ok(true);
        }
        let limit = parent.rows * f64::from(sift_col_connect_refresh_pct) / 100.0;
        let (most, mut keys) = (limit.max(1.0) as u32, SiftConnKeysC::default());
        let why =
            conn_changed_impl(&*parent.heap, &*parent.index, stamp, snap, most, false, 2, ptr::null_mut(), &mut keys)?;
        if why != SIFT_CONN_OK {
            return Ok(true);
        }
        let clean = (stamp.reserved & SIFT_CONN_STAMP_CLEAN) != 0;
        let inserted = if clean { None } else { sift_r3_conn_stamp_inserted_since(stamp, parent.horizon) };
        let changed = u64::from(keys.n) + inserted.map_or(0, |inserted| inserted.saturating_sub(keys.nkept));
        sift_conn_keys_free(&mut keys);
        Ok(changed as f64 >= limit)
    }
}
/// What the segments of an index say together about one of its connections.
#[derive(Debug)]
pub(crate) struct FoundProof {
    pub(crate) oldest: SiftConnStampC,
    pub(crate) clean: bool,
    /// Why the found flags cannot be trusted, none when they can.
    pub(crate) refused: Option<&'static CStr>,
}
/// # Safety
/// `index` is an open Format 1 index.
pub(crate) unsafe fn found_proof(index: &sift_abi::HostRel, c: c_int) -> Result<FoundProof, SiftError> {
    unsafe {
        let dir: *mut c_void = host_out(ptr::null_mut(), |output, err| {
            sift_rs_col_dir_read(&*index.as_ptr(), 0, false, ptr::null(), output, err)
        })?;
        let mut nsegs: c_int = 0;
        let segs = sift_r3_dir_segs(dir.cast(), &mut nsegs);
        let segments = opt_slice(segs, nsegs.max(0) as usize);
        let mut proof = FoundProof { oldest: SiftConnStampC::default(), clean: true, refused: None };
        for segment in segments {
            if sift_r3_conn_wbuf_rows(index, segment)?.is_some_and(|rows| rows > 0) {
                return Ok(FoundProof { refused: Some(c"write buffer"), ..proof });
            }
        }
        let cur = sift_r3_mcxt_current();
        for entry in segments.iter().filter(|entry| entry.kind == SIFT_SEG_IMMUTABLE) {
            let seg: *mut SiftColSegmentC = cseg_open_impl(index.as_ptr(), entry, sift_pg_base::pg::context(cur))?;
            let stamp = if c < (*seg).nconn { (*seg).conn[c as usize] } else { SiftConnStampC::default() };
            cseg_close_impl(seg)?;
            proof.clean &= (stamp.reserved & SIFT_CONN_STAMP_CLEAN) != 0;
            if stamp.lineage == 0 {
                return Ok(FoundProof { refused: Some(c"segment without stamp"), ..proof });
            }
            if proof.oldest.lineage != 0 && proof.oldest.lineage != stamp.lineage {
                return Ok(FoundProof { refused: Some(c"stamps of two journals"), ..proof });
            }
            if proof.oldest.lineage == 0 || sift_abi::xid::xid_precedes(stamp.xmin, proof.oldest.xmin) {
                proof.oldest = stamp;
            }
        }
        if proof.oldest.lineage == 0 {
            proof.refused = Some(c"no segment");
        }
        Ok(proof)
    }
}
