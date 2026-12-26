use core::ffi::c_char;
use core::ffi::c_void;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

host_group! { f2_part: F2PartHost {
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_dict_code(
        v: i64,
        d: *const sift_pg_core::abi::SiftGranuleDict,
        code_out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_frame_f8(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        frame: u32,
        out: *mut f64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_frame_ref(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row: u16,
        ref_out: *mut crate::host::types::CFrameRef,
        framed_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_frame_str(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        frame: u32,
        off: *mut *mut u32,
        bytes: *mut *mut c_char,
        n_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_str(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row: u16,
        p: *mut *const c_char,
        len: *mut u32,
        valid_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_str_codes(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        codes: *mut u32,
        isnull: *mut bool,
        dict: *mut sift_pg_core::abi::SiftGranuleDict,
        coded_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_strs(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        out: *mut sift_pg_core::abi::CSiftStrCell,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_tag(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row: u16,
        tag_out: *mut u8,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_str_codes_cap(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        codes: *mut u32,
        cap: u32,
        isnull: *mut bool,
        dict: *mut sift_pg_core::abi::SiftGranuleDict,
        coded_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
    raw sift_rs_exc_reader_open(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        er: *mut crate::host::types::CExcReader,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_chunk_len(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        len_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_exc_payload_in(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row: i32,
        er: *mut crate::host::types::CExcReader,
        len_out: *mut u32,
        pay_out: *mut *const c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_strs_range(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        from: i32,
        to_in: i32,
        all_rows: bool,
        out: *mut sift_pg_core::abi::CSiftStrCell,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_tags(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        tag: *mut u8,
        n_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
        stopped_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_exc_reader_close(er: *mut crate::host::types::CExcReader);
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_f8(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        out: *mut f64,
        isnull: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_ints(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        out: *mut i64,
        isnull: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_open(
        rec: *const c_char,
        len: u32,
        desc: *const crate::host::types::CGranuleDesc,
        out_view: *mut crate::host::types::CGranuleView,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_open_part(
        rel: *mut c_void,
        part: *const c_void,
        rec: *const c_char,
        len: u32,
        desc: *const crate::host::types::CGranuleDesc,
        out_view: *mut crate::host::types::CGranuleView,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_f8(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        out: *mut f64,
        isnull: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_point_ints(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        rows: *const u16,
        nrows: u16,
        out: *mut i64,
        isnull: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_tids_head(
        v: *const crate::host::types::CGranuleView,
        w: i32,
        out: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cc_blob_ints(
        p: *const c_char,
        avail: u32,
        nvals: u32,
        k0: i32,
        k1: i32,
        out: *mut i64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_dict(
        c: *const crate::host::types::CChunk,
        d: *mut sift_pg_core::abi::SiftGranuleDict,
        codes: *mut *const c_char,
        codes_len: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_exc_mask(
        c: *const crate::host::types::CChunk,
        out: *mut *const u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_f8(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        out: *mut f64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_f8_sel(
        c: *const crate::host::types::CChunk,
        idx: *const u32,
        m: i32,
        out: *mut f64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_ints(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        out: *mut i64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_nonnull_rows(
        rf: *const sift_pg_core::abi::SiftChunkRef,
        p: *const c_char,
        len: u32,
        nrows: i32,
        out: *mut u16,
        cap: u16,
        out_cnt: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_open(
        v: *const crate::host::types::CGranuleView,
        idx: i32,
        c: *mut crate::host::types::CChunk,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_strs_own(
        c: *const crate::host::types::CChunk,
        k0: i32,
        k1: i32,
        p: *mut *const c_char,
        len: *mut u32,
        own: *mut crate::host::types::CStrOwn,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_validity_len(
        rf: *const sift_pg_core::abi::SiftChunkRef,
        nrows: i32,
        out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_nonnull_rows(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        out: *mut u16,
        cap: u16,
        out_cnt: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_chunk_put(
        body: *mut sift_pg_core::abi::CStringInfoData,
        col: *const crate::host::types::CColIn,
        n: i32,
        rf: *mut sift_pg_core::abi::SiftChunkRef,
        opt: *const crate::host::types::CChunkOpts,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
    raw sift_r3_dict_code(
        d: *const crate::host::types::CR3DictEnc,
        s: *const c_char,
        len: u32,
        out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_dict_enc_build(
        col: *const crate::host::types::CColIn,
        n: i32,
        out: *mut *mut crate::host::types::CR3DictEnc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_cfilt_compile(
        cp: *mut crate::host::types::CCfiltPred,
        def: *const crate::host::types::CR3ColDef,
        p: *const crate::host::types::CColPred,
        ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_dict_pred_prepare(
        p: *const crate::host::types::CColPred,
        n: u32,
        off: *const u32,
        bytes: *const c_char,
        out: *mut *mut crate::host::types::CR3DictPredCache,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_fsst_pred_prepare(
        fsst: *const c_void,
        p: *const crate::host::types::CColPred,
        out: *mut *mut crate::host::types::CFsstPredCache,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
    raw sift_r3_granule_filter_compressed_live_ex(
        v: *const crate::host::types::CGranuleView,
        cp: *const crate::host::types::CCfiltPred,
        live: *const u64,
        out_mask: *mut u64,
        recheck_mask: *mut u64,
        has_recheck: *mut bool,
        res_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_fsst_chunk_offsets(
        f: *mut crate::host::types::CFsstChunk,
        nn: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_fsst_chunk_open(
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
        own: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_write_joined(
        rel: *mut c_void,
        part_id: u32,
        part_gen: u64,
        level: u16,
        src: *const *mut c_void,
        sdesc: *const crate::host::types::CPartDesc,
        n: i32,
        freeze: bool,
        preagg_decl: *const c_void,
        kll: *mut c_void,
        granules_out: *mut u64,
        writer_bytes_out: *mut u64,
        out: *mut crate::host::types::CPartDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe part_flags(p: *const c_void) -> u32;
    #[cfg(feature = "host-pg")]
    safe part_remote(p: *const c_void) -> *const c_void;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_load(
        rel: *mut c_void,
        lg: *mut crate::host::types::part::CLazyGranule,
        chunks: *const i32,
        n: i32,
        out: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_load_framed(
        rel: *mut c_void,
        lg: *mut crate::host::types::part::CLazyGranule,
        chunks: *const i32,
        n: i32,
        rows: *const u16,
        nrows: i32,
        sparse_decodes: *mut u64,
        out: *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_open_batch(
        rel: *mut c_void,
        part: *const c_void,
        dir: *const crate::host::types::CGranuleDesc,
        granules: *const u32,
        n: i32,
        batch: *mut crate::host::types::part::CLazyGranule,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_lazy_granule_open_desc(
        rel: *mut c_void,
        part: *const c_void,
        g: u32,
        gd: *const crate::host::types::CGranuleDesc,
        lg: *mut crate::host::types::part::CLazyGranule,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_codec_dicts(
        rel: *mut c_void,
        part: *const c_void,
        out: *mut *const crate::host::types::part::CPartDicts,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dict_load(
        rel: *mut c_void,
        part: *const c_void,
        col: i32,
        kind: u16,
        out: *mut *const crate::host::types::part::CPartDict,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dict_strings(
        rel: *mut c_void,
        part: *const c_void,
        out: *mut *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dicts(
        rel: *mut c_void,
        part: *const c_void,
        out: *mut *const crate::host::types::part::CPartDicts,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_dicts_verify(
        rel: *mut c_void,
        part: *const c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_granule_dir(
        rel: *mut c_void,
        part: *const c_void,
        out: *mut *mut crate::host::types::CGranuleDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_gdesc(
        rel: *mut c_void,
        part: *const c_void,
        g: u32,
        out: *mut crate::host::types::CGranuleDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_granule_cols(
        rel: *mut c_void,
        part: *const c_void,
        g: u32,
        want: *const bool,
        desc: *mut crate::host::types::CGranuleDesc,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_granule_into(
        rel: *mut c_void,
        part: *const c_void,
        g: u32,
        want: *const bool,
        d: *const crate::host::types::CGranuleDesc,
        rec: *mut c_char,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_nonnull_rows(
        rel: *mut c_void,
        part: *const c_void,
        gdesc: *const crate::host::types::CGranuleDesc,
        col: i32,
        out_rows: *mut u16,
        cap: u16,
        out: *mut u16,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_tstride(
        rel: *mut c_void,
        part: *const c_void,
        g: u32,
        n_out: *mut i32,
        out: *mut *mut sift_pg_core::abi::CTimeStride,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_vers(
        rel: *mut c_void,
        part: *const c_void,
        dir: *const crate::host::types::CGranuleDesc,
        g: u32,
        out: *mut *mut crate::host::types::CRowVer,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_read_tids(
        rel: *mut c_void,
        part: *const c_void,
        dir: *const crate::host::types::CGranuleDesc,
        g: u32,
        out: *mut *mut u64,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_visit_tids(
        rel: *mut c_void,
        part: *const c_void,
        dir: *const crate::host::types::CGranuleDesc,
        g0: u32,
        n: u32,
        mode: i32,
        visit: unsafe extern "C" fn(*mut c_void, u32, *const u64, u16),
        arg: *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_part_add_section(
        secs: *mut crate::host::types::CSecInput,
        n: *mut i32,
        tag: u16,
        flags: u16,
        data: *const c_void,
        len: u64,
        inl: bool
    );
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_add_tstride_section(
        secs: *mut crate::host::types::CSecInput,
        nsec: *mut i32,
        ng: u32,
        tstride_off: *mut u32,
        tstride: *const crate::host::types::CPartBuf,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_write_rows(
        rel: *mut c_void,
        part_id: u32,
        part_gen: u64,
        level: u16,
        tier: i32,
        rows: *const c_void,
        memory: *mut *mut c_void,
        out: *mut crate::host::types::CPartDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_rows_granule_len(
        rows: *const c_void,
        from: i32,
        out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    safe rows_col_ids(r: *const c_void) -> *const crate::host::types::CPartColIdentity;
    #[cfg(feature = "host-pg")]
    safe rows_ncol_ids(r: *const c_void) -> i32;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_rows_writer_append(
        w: *mut crate::host::types::CPartRowsWriter,
        rows: *const c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_rows_writer_finish(
        w: *mut crate::host::types::CPartRowsWriter,
        out: *mut crate::host::types::CPartDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_part_rows_writer_open(
        rel: *mut c_void,
        part_id: u32,
        part_gen: u64,
        level: u16,
        tier: i32,
        out: *mut *mut crate::host::types::CPartRowsWriter,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
    raw_c sift_rs_promo_literal(zone_flags: u32, s: *const c_char, len: u32, v: *mut i64) -> bool;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_assemble_buf(
        out: *mut crate::host::types::CPartBuf,
        in_: *const crate::host::types::CGranuleIn,
        bodies: *const crate::host::types::CPartBuf,
        refs: *const sift_pg_core::abi::SiftChunkRef,
        desc_out: *mut crate::host::types::CGranuleDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_granule_chunk_off(
        off: u64,
        len: u64,
        out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_chunk_put_buf(
        body: *mut crate::host::types::CPartBuf,
        ref_: *mut sift_pg_core::abi::SiftChunkRef,
        in_: *const crate::host::types::CGranuleIn,
        c: i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_encode(
        out: *mut sift_pg_core::abi::CStringInfoData,
        in_: *const crate::host::types::CGranuleIn,
        desc_out: *mut crate::host::types::CGranuleDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_granule_encode_buf(
        out: *mut crate::host::types::CPartBuf,
        in_: *const crate::host::types::CGranuleIn,
        desc_out: *mut crate::host::types::CGranuleDesc,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_range_zone_build(
        out: *mut crate::host::types::CPartBuf,
        g: u32,
        nrows: i32,
        cols: *const crate::host::types::CColIn,
        ncols: i32,
        types: *const u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_range_zone_join(
        out: *mut crate::host::types::CPartBuf,
        rel: *mut c_void,
        part: *const c_void,
        goff: u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_rs_range_zone_read(
        rel: *mut c_void,
        part: *const c_void,
        n_out: *mut i32,
        out_ptr: *mut *const crate::host::types::CRangeZone,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
        len: *const i64,
        isnull: *const bool,
        n: u32,
        out: *mut crate::host::types::CArrayLayout,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_array_layout_valid(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        out: *mut crate::host::types::CArrayLayout,
        doc_valid: *mut u64,
        ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_granule_decode_vec(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        row_off: u16,
        nrows: u16,
        dst: *mut crate::host::types::CSiftVec,
        exc_out: *mut *const crate::host::types::CVariantExcStream,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_decode(
        cur: *mut crate::host::types::CGranVecCursor,
        row_off: u32,
        nrows: u16,
        dst: *mut crate::host::types::CSiftVec,
        exc_out: *mut *const crate::host::types::CVariantExcStream,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_key_present(
        cur: *mut crate::host::types::CGranVecCursor,
        row_off: u16,
        nrows: u16,
        out_mask: *mut u64,
        st_out: *mut i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_open(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        vtype: i32,
        cur: *mut crate::host::types::CGranVecCursor,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw sift_r3_vec_cursor_open_key_present(
        v: *const crate::host::types::CGranuleView,
        col: i32,
        cur: *mut crate::host::types::CGranVecCursor,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_pin_dv_granule(
        rel: *mut c_void,
        pin_p: *mut c_void,
        g: u32,
        out: *mut *const crate::host::types::CDvGran,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_part_page_block(part: *const c_void, page: u64) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_part_section(
        part: *const c_void,
        tag: u16
    ) -> *const crate::host::types::CSecDirEntry;
    #[cfg(feature = "host-pg")]
    raw_c sift_part_slice_ranges(
        part: *const c_void,
        sorted: *const sift_abi::ffi::CByteRange,
        n: i32,
        reqs: *mut crate::host::types::CBlockReq,
        slices: *mut crate::host::types::CCopySlice
    ) -> u32;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_part_read_ranges(
        rel: *mut c_void,
        part: *const c_void,
        ranges: *const sift_abi::ffi::CByteRange,
        n: i32,
        dst_base: *mut c_char,
        mode: i32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_part_read_section(
        rel: *mut c_void,
        part: *const c_void,
        tag: u16,
        len_out: *mut u64,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_r3_wide_prefetch_pages(
        rel: *mut c_void,
        part: *const c_void,
        spans: *const [u32; 2],
        nspans: i32,
        want: *const bool,
        want_tids: bool,
        pages_out: *mut u64,
        max_pages: u32,
        out: *mut u32,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
    #[cfg(feature = "host-pg")]
    raw_c sift_rs_point_dir_build(
        rows: *const c_void,
        gstart: *const i32,
        ng: i32,
        part_bytes: u64,
        out: *mut c_void,
        built_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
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
    raw sift_r3_gpu_load_granule_view(
        rel: *mut c_void,
        part: *const c_void,
        gl: u32,
        expected_nrows: u32,
        chunks: *const i32,
        nchunks: i32,
        _load_cx: *mut HostMemCtx,
        view_out: *mut crate::host::types::CGranuleView,
        nrows_ok_out: *mut bool,
        err: *mut SiftErrBuf
    ) -> SiftStatus;
} }
