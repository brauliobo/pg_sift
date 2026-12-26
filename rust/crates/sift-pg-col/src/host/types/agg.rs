use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_I32};
use sift_scope_plan::decl::{ScopeDecl, ScopeRelDecl};
use sift_vec::{SEL_SLACK, VEC_LEN, VEC_WORDS};
use std::ffi::CString;

/// C-ABI mirror of `SiftBatchSel` (`src/agg/batch.h`, `src/agg/vec.h`).
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftBatchSel {
    pub mask: [u64; VEC_WORDS],
    pub sel: [u16; VEC_LEN + SEL_SLACK],
    pub n_raw: u16,
    pub n_active: u16,
    pub all_active: bool,
    pub has_sel: bool,
}

/// C-ABI mirror of `SiftVec` (`src/agg/vec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVec {
    pub data: *mut c_void,
    pub valid: *mut u64,
    pub sel: *mut u16,
    pub len: u16,
    pub all_valid: bool,
    pub dense: bool,
    pub r#type: u32,
    pub scale: i16,
    pub dict: *const c_void,
    pub nan: *const u64,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

impl CSiftVec {
    /// Returns an empty dense `CSiftVec` shell initialized for vector type `ty`.
    #[inline]
    pub const fn empty_typed(ty: u32) -> Self {
        Self {
            r#type: ty,
            dense: true,
            typbyval: true,
            all_valid: false,
            len: 0,
            scale: 0,
            typid: 0,
            typlen: 0,
            data: ptr::null_mut(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            dict: ptr::null(),
            nan: ptr::null(),
        }
    }

    /// Checks whether row `r` is non-null (`sift_vec_valid_at`).
    ///
    /// # Safety
    /// When `!self.all_valid`, `self.valid` must point to at least `(r / 64) + 1` readable `u64` words.
    #[inline]
    pub unsafe fn valid_at(&self, r: usize) -> bool {
        if self.all_valid || self.valid.is_null() {
            return true;
        }
        // SAFETY: caller guarantees `self.valid` covers word `r >> 6`.
        let word = unsafe { *self.valid.add(r >> 6) };
        ((word >> (r & 63)) & 1) != 0
    }

    /// Reads integer value at row `r` as `i64` (`sift_vec_int`).
    ///
    /// # Safety
    /// `self.data` must point to a valid array of `self.type` with at least `r + 1` elements.
    #[inline]
    pub unsafe fn int_at(&self, r: usize) -> i64 {
        match self.r#type {
            // SAFETY: caller guarantees `self.data` holds `i32` lanes.
            SVEC_I32 => i64::from(unsafe { *self.data.cast::<i32>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `u8` lanes.
            SVEC_BOOL => i64::from(unsafe { *self.data.cast::<u8>().add(r) }),
            // SAFETY: caller guarantees `self.data` holds `i64` lanes.
            _ => unsafe { *self.data.cast::<i64>().add(r) },
        }
    }
}

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPfPlan` (`src/col/f2/prefetch/prefetch.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfPlan {
    pub runs: *mut CSiftPfRun,
    pub nruns: u32,
    pub total_pages: u64,
    pub cursor_run: u32,
    pub cursor_page: u32,
}

#[derive(Debug)]
pub struct OwnedScopeRel {
    pub schema: Option<CString>,
    pub name: CString,
    pub a: CString,
    pub b: CString,
    pub index_name: Option<CString>,
}

pub use OwnedScopeRel as CScopeRel;

impl OwnedScopeRel {
    pub fn from_decl(d: &ScopeRelDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            schema: d.schema.as_deref().map(to_cs),
            name: to_cs(&d.name),
            a: to_cs(&d.col_a),
            b: to_cs(&d.col_b),
            index_name: d.index_name.as_deref().map(to_cs),
        }
    }

    pub fn as_view(&self) -> SiftRsScopeRelView {
        SiftRsScopeRelView {
            schema: self.schema.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            name: self.name.as_ptr(),
            a: self.a.as_ptr(),
            b: self.b.as_ptr(),
            index_name: self.index_name.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
        }
    }
}

/// Opaque parsed scope list owned by Rust until materialized in PG `MemoryContext`.
#[derive(Debug)]
pub struct SiftRsScopeParsed {
    pub specs: Vec<OwnedScopeSpec>,
}

/// Borrowed C-ABI view of one `SiftScopeRel` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeRelView {
    pub schema: *const c_char,
    pub name: *const c_char,
    pub a: *const c_char,
    pub b: *const c_char,
    pub index_name: *const c_char,
}

impl Default for SiftRsScopeRelView {
    fn default() -> Self {
        Self {
            schema: ptr::null(),
            name: ptr::null(),
            a: ptr::null(),
            b: ptr::null(),
            index_name: ptr::null(),
        }
    }
}

/// Borrowed C-ABI view of one `SiftScopeSpec` (`src/col/scope/scope.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SiftRsScopeSpecView {
    pub key_name: *const c_char,
    pub fk: *const c_char,
    pub rel: SiftRsScopeRelView,
    pub has_joined: bool,
    pub joined: SiftRsScopeRelView,
    pub has_via: bool,
    pub via: SiftRsScopeRelView,
    pub ncols: u32,
    pub max_multiplicity: f64,
    pub raw_text: *const c_char,
}

pub use sift_pg_bm25::SiftSegEntry;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftPfRun` (`src/col/f2/prefetch/prefetch.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPfRun {
    pub first: u64,
    pub npages: u32,
}

#[derive(Debug)]
pub struct OwnedScopeSpec {
    pub key_name: CString,
    pub fk: CString,
    pub rel: OwnedScopeRel,
    pub joined: Option<OwnedScopeRel>,
    pub via: Option<OwnedScopeRel>,
    pub cols: Vec<CString>,
    pub max_multiplicity: f64,
    pub raw_text: CString,
}

impl OwnedScopeSpec {
    pub fn from_decl(d: &ScopeDecl) -> Self {
        let to_cs = |s: &str| CString::new(s).unwrap_or_default();
        Self {
            key_name: to_cs(&d.key_name),
            fk: to_cs(&d.fk),
            rel: OwnedScopeRel::from_decl(&d.rel),
            joined: d.joined.as_ref().map(OwnedScopeRel::from_decl),
            via: d.via.as_ref().map(OwnedScopeRel::from_decl),
            cols: d.cols.iter().map(|c| to_cs(c)).collect(),
            max_multiplicity: d.max_multiplicity.unwrap_or(0.0),
            raw_text: to_cs(&d.raw_text),
        }
    }
}

pub use sift_pg_bm25::seg_abi::SIFT_NSECTIONS;
