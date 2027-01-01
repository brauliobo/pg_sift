#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

#[cfg(feature = "host-pg")]
use crate::host::types::{
    CArrayLayout, CCfiltPred, CChunk, CColPred, CGranVecCursor, CGranuleDesc, CGranuleIn, CGranuleView, CPartBuf,
    CR3ColDef, CR3DictPredCache, CSiftVec, CVariantExcStream, OpenPart, part,
};

host_group! { f2_part: F2PartHost {
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_dict_code(v: i64, d: &sift_pg_core::abi::SiftGranuleDict) -> Result<u32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_str(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row: u16,
        p: *mut *const c_char,
        len: *mut u32,
        valid_out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_str_codes(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        codes: *mut u32,
        isnull: *mut bool,
        dict: *mut sift_pg_core::abi::SiftGranuleDict,
        coded_out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_strs(
        v: &crate::host::types::CGranuleView,
        col: i32,
        rows: &[u16],
        out: &mut [sift_pg_core::abi::CSiftStrCell]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_tag(
        v: &crate::host::types::CGranuleView,
        col: i32,
        row: u16,
        tag_out: &mut u8) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_str_codes_cap(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        codes: *mut u32,
        cap: u32,
        isnull: *mut bool,
        dict: *mut sift_pg_core::abi::SiftGranuleDict,
        coded_out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_str_codes_runs(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        runs: *const [u32; 2],
        nruns: i32,
        codes: *mut u32,
        valid: *mut u64,
        dict: *mut sift_pg_core::abi::SiftGranuleDict,
        coded_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_chunk_len(
        v: &crate::host::types::CGranuleView,
        col: i32,
        len_out: &mut i32) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_exc_payload_in(
        v: &crate::host::types::CGranuleView,
        col: i32,
        row: i32,
        er: &mut crate::host::types::CExcReader,
        len_out: &mut u32,
        pay_out: &mut *const c_char) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_strs_range(
        v: &crate::host::types::CGranuleView,
        col: i32,
        from: i32,
        to_in: i32,
        all_rows: bool,
        out: &mut [sift_pg_core::abi::CSiftStrCell]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_tags(
        v: &crate::host::types::CGranuleView,
        col: i32,
        tag: &mut [u8]) -> Result<i32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_visit_wide(
        v: *const crate::host::types::CGranuleView,
        c0_in: i32,
        c1_in: i32,
        cols: *const bool,
        r0_in: i32,
        r1_in: i32,
        visit: unsafe extern "C" fn(*const crate::host::types::CGranuleView, i32, u16, *const core::ffi::c_char, u32, *mut c_void) -> bool,
        arg: *mut c_void,
        stopped_out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_exc_reader_close(er: &mut crate::host::types::CExcReader);
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_f8(
        v: &crate::host::types::CGranuleView,
        col: i32,
        out: &mut [f64],
        isnull: &mut [bool]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_ints(
        v: &crate::host::types::CGranuleView,
        col: i32,
        out: &mut [i64],
        isnull: &mut [bool]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_open(
        rec: &[u8],
        desc: Option<&crate::host::types::CGranuleDesc>) -> Result<crate::host::types::CGranuleView, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_open_part(
        reader: crate::host::types::PartReader<'_>,
        rec: &[u8],
        desc: Option<&crate::host::types::CGranuleDesc>) -> Result<crate::host::types::CGranuleView, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_f8(
        v: &crate::host::types::CGranuleView,
        col: i32,
        rows: &[u16],
        out: &mut [f64],
        isnull: &mut [bool]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_ints(
        v: &crate::host::types::CGranuleView,
        col: i32,
        rows: &[u16],
        out: &mut [i64],
        isnull: &mut [bool]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_tids_head(v: &CGranuleView, out: &mut [u64]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_dict(
        c: &CChunk,
        d: &mut sift_pg_core::abi::SiftGranuleDict,
        codes: &mut *const c_char,
        codes_len: &mut u32
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_exc_mask(c: &CChunk) -> Result<*const u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_f8(c: &CChunk, k0: i32, k1: i32, out: &mut [f64]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_f8_sel(c: &CChunk, idx: &[u32], out: &mut [f64]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_nonnull_rows(
        rf: &sift_pg_core::abi::SiftChunkRef,
        body: &[u8],
        nrows: i32,
        out: &mut [u16]
    ) -> Result<u16, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_open(
        v: *const crate::host::types::CGranuleView,
        idx: i32,
        c: *mut crate::host::types::CChunk) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_strs_own(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        p: *mut *const c_char,
        len: *mut u32,
        own: *mut crate::host::types::CStrOwn) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_validity_len(
        rf: &sift_pg_core::abi::SiftChunkRef,
        nrows: i32
    ) -> Result<u32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_nonnull_rows(
        v: &CGranuleView,
        col: i32,
        out: &mut [u16]
    ) -> Result<u16, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_put(
        body: *mut sift_pg_core::abi::CStringInfoData,
        col: *const crate::host::types::CColIn,
        n: i32,
        rf: *mut sift_pg_core::abi::SiftChunkRef,
        opt: *const crate::host::types::CChunkOpts) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_put_cc_ints(
        s: *mut sift_pg_core::abi::CStringInfoData,
        vals: *const i64,
        n: i32,
        opt: *const crate::host::types::CChunkOpts,
        out_enc: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_dict_enc_build(col: *const crate::host::types::CColIn,
        n: i32,
        out: *mut *mut crate::host::types::CR3DictEnc) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cfilt_compile(
        cp: &mut CCfiltPred,
        def: &CR3ColDef,
        p: &CColPred
    ) -> Result<bool, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_dict_pred_prepare(
        p: &CColPred,
        dict: part::StrDict<'_>
    ) -> Result<*mut CR3DictPredCache, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_filter_compressed_live(
        v: *const crate::host::types::CGranuleView,
        cp: *const crate::host::types::CCfiltPred,
        live: *const u64,
        out_mask: *mut u64,
        res_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    #[cfg(feature = "host-pg")]
    raw sift_rs_fsst_chunk_open(
        c: *const crate::host::types::CChunk,
        f: *mut crate::host::types::CFsstChunk,
        ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_fsst_chunk_range(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        out: *mut *const c_char,
        len: *mut u32,
        own: *mut *mut c_void) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_load(
        rel: &sift_abi::HostRel,
        lg: &mut crate::host::types::part::CLazyGranule,
        chunks: &[i32]) -> Result<u64, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_load_framed(
        rel: *mut sift_abi::HostRel,
        lg: *mut crate::host::types::part::CLazyGranule,
        chunks: *const i32,
        n: i32,
        rows: *const u16,
        nrows: i32,
        sparse_decodes: *mut u64,
        out: *mut u64) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_open_batch(
        reader: crate::host::types::PartReader<'_>,
        dir: &[crate::host::types::CGranuleDesc],
        granules: &[u32],
        batch: &mut [crate::host::types::part::CLazyGranule]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_open_desc(
        reader: crate::host::types::PartReader<'_>,
        g: u32,
        gd: &crate::host::types::CGranuleDesc,
        lg: &mut crate::host::types::part::CLazyGranule) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_codec_dicts(
        rel: &sift_abi::HostRel,
        part: OpenPart<'_>
    ) -> Result<*const part::CPartDicts, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dict_load(
        reader: crate::host::types::PartReader<'_>,
        col: i32,
        kind: u16) -> Result<Option<&part::CPartDict>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dicts(
        rel: &sift_abi::HostRel,
        part: OpenPart<'_>
    ) -> Result<*const part::CPartDicts, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dicts_verify(rel: &sift_abi::HostRel, part: OpenPart<'_>) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_granule_dir(reader: crate::host::types::PartReader<'_>) -> Result<sift_pg_base::pg::PgSlice<'_, crate::host::types::CGranuleDesc>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_gdesc(
        rel: &sift_abi::HostRel,
        part: OpenPart<'_>,
        g: u32
    ) -> Result<CGranuleDesc, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_granule_cols <'a> (
        reader: crate::host::types::PartReader<'a>,
        g: u32,
        want: Option<&[bool]>) -> Result<(crate::host::types::CGranuleDesc, sift_pg_base::pg::PgSlice<'a, u8>), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_granule_into(
        reader: crate::host::types::PartReader<'_>,
        g: u32,
        want: Option<&[bool]>,
        d: &crate::host::types::CGranuleDesc,
        rec: &mut [u8]) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_nonnull_rows(
        reader: crate::host::types::PartReader<'_>,
        gd: &crate::host::types::CGranuleDesc,
        col: i32,
        rows: &mut [u16]) -> Result<u16, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_tstride(
        reader: crate::host::types::PartReader<'_>,
        g: u32) -> Result<Option<sift_pg_base::pg::PgSlice<'_, sift_pg_core::abi::CTimeStride>>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_vers <'a> (
        reader: crate::host::types::PartReader<'a>,
        dir: &[crate::host::types::CGranuleDesc],
        g: u32) -> Result<Option<sift_pg_base::pg::PgSlice<'a, crate::host::types::CRowVer>>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_tids(input: crate::host::types::GranuleReader<'_>,g:u32) -> Result<sift_pg_base::pg::PgSlice<'_, u64>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_write_rows(
        rel: &sift_abi::HostRel,
        part_id: u32,
        part_gen: u64,
        level: u16,
        tier: i32,
        rows: &sift_abi::handles::SiftRows) -> Result<crate::host::types::CPartDesc, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_promo_strs(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        p: *mut *const c_char,
        len: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_promo_literal(zone_flags: u32, s: *const c_char, len: u32, v: *mut i64) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_encode(
        out: &mut sift_pg_core::abi::CStringInfoData,
        input: &CGranuleIn
    ) -> Result<CGranuleDesc, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_encode_buf(
        out: &mut CPartBuf,
        input: &CGranuleIn
    ) -> Result<CGranuleDesc, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_rs_range_zone_read(
        reader: crate::host::types::PartReader<'_>) -> Result<Option<sift_pg_base::pg::PgSlice<'_, crate::host::types::CRangeZone>>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cfstr_bits_live(
        cp: *const crate::host::types::CCfiltPred,
        c: *const crate::host::types::CChunk,
        dense_live: *const u64,
        live_nn: u32,
        dense: *mut u64,
        handled_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cfstr_bits_live_in(
        m: *mut crate::host::types::CStrMemo,
        cp: *const crate::host::types::CCfiltPred,
        c: *const crate::host::types::CChunk,
        dense_live: *const u64,
        live_nn: u32,
        dense: *mut u64,
        handled_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cfstr_memo_strs_in(
        m: *const crate::host::types::CStrMemo,
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        out: *mut sift_pg_core::abi::CSiftStrCell,
        found_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_array_layout_from_lengths(
        len: &[i64],
        isnull: &[bool],
        out: &mut CArrayLayout
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_array_layout_valid(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        out: *mut crate::host::types::CArrayLayout,
        doc_valid: *mut u64,
        ok_out: *mut bool) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_decode_vec(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row_off: u16,
        nrows: u16,
        dst: *mut crate::host::types::CSiftVec,
        exc_out: *mut *const crate::host::types::CVariantExcStream) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_decode(
        cur: &mut CGranVecCursor,
        row_off: u32,
        nrows: u16,
        dst: &mut CSiftVec,
        want_exc: bool
    ) -> Result<*const CVariantExcStream, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_key_present(
        cur: &mut CGranVecCursor,
        row_off: u16,
        nrows: u16,
        out_mask: &mut [u64]
    ) -> Result<i32, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_open(
        v: &CGranuleView,
        col: i32,
        vtype: i32,
        cur: &mut CGranVecCursor
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_open_key_present(
        v: &CGranuleView,
        col: i32,
        cur: &mut CGranVecCursor
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_pin_dv_granule(
        rel: *mut sift_abi::HostRel,
        pin_p: *mut c_void,
        g: u32,
        out: *mut *const crate::host::types::CDvGran) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw_c sift_part_page_block(part: *const crate::host::types::CSiftPart, page: u64) -> u32;
    #[cfg(feature = "host-pg")]
    raw sift_part_slice_ranges(
        part: *const crate::host::types::CSiftPart,
        sorted: *const sift_abi::ffi::CByteRange,
        n: i32,
        reqs: *mut crate::host::types::CBlockReq,
        slices: *mut crate::host::types::CCopySlice
    ) -> u32;
    #[cfg(feature = "host-pg")]
    safe sift_r3_part_read_ranges(
        rel: &sift_abi::HostRel,
        part: OpenPart<'_>,
        ranges: &[sift_abi::ffi::CByteRange],
        dst: &mut [u8],
        mode: i32
    ) -> Result<(), sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_section(reader: crate::host::types::PartReader<'_>, tag: u16) -> Result<Option<sift_pg_base::pg::PgSlice<'_, u8>>, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw sift_r3_wide_prefetch_pages(
        rel: &sift_abi::HostRel,
        part: OpenPart<'_>,
        spans: &[[u32; 2]],
        want: Option<&[bool]>,
        want_tids: bool,
        pages: &mut [u64]
    ) -> Result<usize, sift_host::SiftError>;
    #[cfg(feature = "host-pg")]
    raw_c sift_vis_granule_class(
        d: *const crate::host::types::CPartDesc,
        g: *const crate::host::types::CGranuleDesc,
        dv_xid_max: u64,
        pend_hit: bool,
        snap_xmin: u64
    ) -> i32;
    #[cfg(feature = "host-pg")]
    raw_c sift_vis_part_class(
        d: *const crate::host::types::CPartDesc,
        has_pend_del: bool,
        snap_xmin: u64
    ) -> i32;
    #[cfg(feature = "host-pg")]
    checked sift_r3_gpu_load_granule_view(
        rel: &sift_abi::HostRel,
        part: *const crate::host::types::CSiftPart,
        gl: u32,
        expected_nrows: u32,
        chunks: *const i32,
        nchunks: i32,
        _load_cx: *mut HostMemCtx,
        view_out: *mut crate::host::types::CGranuleView,
        nrows_ok_out: *mut bool);
} }
