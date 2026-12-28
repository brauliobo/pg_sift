//! Pure column-eligibility, batch-capacity, and wide-vector slot logic for
//! `open_scan` (`src/agg/open_scan.h`), `#![forbid(unsafe_code)]`.

use crate::agg_tail::SIFT_AGG_SCALE_DATUM;
use crate::unnest::plan::SAGG_SRC_ATTR;
use sift_abi::agg::{SAGG_COUNT_STAR, SAGG_GEN_PG, SAGG_GROUPING, SAGG_OSA, SAGG_STRING_AGG};

pub(crate) const OPEN_SCAN_MAX_COLS: usize = 256;

const BOOL_OID: u32 = 16;
const INT8_OID: u32 = 20;
const INT2_OID: u32 = 21;
const INT4_OID: u32 = 23;
pub(crate) const TEXT_OID: u32 = 25;
const FLOAT4_OID: u32 = 700;
const FLOAT8_OID: u32 = 701;
pub(crate) const VARCHAR_OID: u32 = 1043;
const DATE_OID: u32 = 1082;
const TIMESTAMP_OID: u32 = 1114;
const TIMESTAMPTZ_OID: u32 = 1184;
const NUMERIC_OID: u32 = 1700;
const JSONB_OID: u32 = 3802;

use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
    SVEC_F64, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW,
};

use sift_abi::agg::JSON_LEAF_VIRTUAL_ATT as SIFT_AGG_JLEAF_VATT;
const SIFT_AGG_JVIRT_VATT: i32 = 3 << 13;
const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
const SIFT_AGG_JTYPE_VATT: i32 = SIFT_AGG_JVIRT_VATT;
const SIFT_AGG_JTEXT_VATT: i32 = SIFT_AGG_JVIRT_VATT + SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JF8_VATT: i32 = SIFT_AGG_JVIRT_VATT + 2 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JB_VATT: i32 = SIFT_AGG_JVIRT_VATT + 3 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JPRES_VATT: i32 = SIFT_AGG_JVIRT_VATT + 4 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JHELD_VATT: i32 = SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JINT_VATT: i32 = SIFT_AGG_JVIRT_VATT + 6 * SIFT_AGG_JVIRT_SPAN;
const SIFT_AGG_JMEMBER_VATT: i32 = SIFT_AGG_JVIRT_VATT + 7 * SIFT_AGG_JVIRT_SPAN;

/// Maps a PostgreSQL type OID to its `SiftAggClass`.
#[must_use]
pub(crate) fn agg_class_of_typid(typid: u32) -> u32 {
    match typid {
        INT2_OID | INT4_OID | DATE_OID => SAGG_C_I32,
        INT8_OID | TIMESTAMP_OID | TIMESTAMPTZ_OID | NUMERIC_OID => SAGG_C_I64,
        FLOAT4_OID | FLOAT8_OID => SAGG_C_F64,
        BOOL_OID => SAGG_C_BOOL,
        TEXT_OID | VARCHAR_OID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    }
}

/// Computes `sift_agg_col_class(c)`.
#[must_use]
pub fn col_class(typid: u32, scale: i32) -> u32 {
    if scale == SIFT_AGG_SCALE_DATUM || typid == JSONB_OID {
        SAGG_C_DATUM
    } else {
        agg_class_of_typid(typid)
    }
}

/// Computes `sift_agg_col_batch_attno(c)`.
#[must_use]
pub fn col_batch_attno(
    attno: i32,
    typid: u32,
    jleaf: i32,
    jmember: i32,
    jtype: bool,
    jsonb_cast: bool,
    jint: bool,
) -> i32 {
    if jleaf == 0 {
        return attno;
    }
    if !jtype {
        return SIFT_AGG_JLEAF_VATT + jleaf - 1;
    }
    if jmember > 0 {
        return SIFT_AGG_JMEMBER_VATT + 2 * (jmember - 1) + i32::from(jsonb_cast);
    }
    let base = if jtype {
        if typid == BOOL_OID {
            SIFT_AGG_JPRES_VATT
        } else {
            SIFT_AGG_JTYPE_VATT
        }
    } else if jint {
        SIFT_AGG_JINT_VATT
    } else if typid == FLOAT8_OID || typid == FLOAT4_OID {
        SIFT_AGG_JF8_VATT
    } else if typid == BOOL_OID {
        SIFT_AGG_JB_VATT
    } else if typid == INT8_OID {
        SIFT_AGG_JHELD_VATT
    } else {
        SIFT_AGG_JTEXT_VATT
    };
    base + jleaf - 1
}

/// Returns whether a column is supported by `sift_agg_open_scan_ok`.
#[must_use]
pub fn open_scan_col_ok(attno: i32, src: u32, jleaf: i32, derive: i32, typid: u32) -> bool {
    let cls = agg_class_of_typid(typid);
    attno > 0
        && src == SAGG_SRC_ATTR
        && jleaf == 0
        && derive == 0
        && typid != NUMERIC_OID
        && matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_F64 | SAGG_C_TEXT)
}

/// Returns whether an aggregate call is supported by `sift_agg_open_scan_ok`.
#[must_use]
pub fn open_scan_agg_ok(
    kind: u32,
    fclause: i32,
    nxcols: i32,
    arg_ok: bool,
    arg2_attno: i32,
    arg2_ok: bool,
) -> bool {
    if kind == SAGG_GEN_PG || kind == SAGG_OSA || kind == SAGG_STRING_AGG || fclause != 0 {
        return false;
    }
    let reads_col = kind != SAGG_COUNT_STAR && kind != SAGG_GROUPING;
    (!reads_col || arg_ok) && (arg2_attno == 0 || arg2_ok) && nxcols == 0
}

/// Selects the wide `SiftVecType` for an open-scan input column (`wide_col`).
#[must_use]
pub fn open_scan_wide_vec_type(typid: u32) -> u32 {
    match agg_class_of_typid(typid) {
        SAGG_C_F64 => SVEC_F64,
        SAGG_C_TEXT => SVEC_STRVIEW,
        _ => {
            if typid == NUMERIC_OID {
                SVEC_NUM64
            } else {
                SVEC_I64
            }
        }
    }
}

/// Deduplicated `(attno, jmember, cls)` tracker bounded by `cap` (`BatchCols`).
#[derive(Debug)]
pub struct BatchColSet {
    cap: usize,
    entries: [(i32, i32, u32); OPEN_SCAN_MAX_COLS + 1],
    len: usize,
}

impl BatchColSet {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.min(OPEN_SCAN_MAX_COLS),
            entries: [(0, 0, 0); OPEN_SCAN_MAX_COLS + 1],
            len: 0,
        }
    }

    /// Inserts `(attno, jmember, cls)` if not already present and within `cap`.
    pub fn insert(&mut self, attno: i32, jmember: i32, cls: u32) {
        if self.len > self.cap {
            return;
        }
        let key = (attno, jmember, cls);
        for item in &self.entries[..self.len] {
            if *item == key {
                return;
            }
        }
        if self.len < self.entries.len() {
            self.entries[self.len] = key;
            self.len += 1;
        }
    }

    #[must_use]
    pub fn fits(&self, qual_cols: usize) -> bool {
        self.len.saturating_add(qual_cols) <= self.cap
    }
}
