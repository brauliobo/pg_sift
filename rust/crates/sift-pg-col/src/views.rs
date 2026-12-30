//! Borrowed boundary views over columnar schemas, scope specs, and shred specs/nodes.
//!
//! Each view validates null/length invariants once at the FFI boundary and exposes
//! safe Rust slices (`&'a [T]`) and `Option<&'a ...>` accessors.

use sift_pg_base::abi::sift_types::SiftColDef;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::guard::opt_slice;

use crate::host::types::{
    CSiftShredColDef, CSiftShredGroupDef, CSiftShredMember, CSiftShredNode, CSiftShredSpec,
    SiftColSchema,
};
use crate::scope_options::{SiftRsScopeRelView, SiftRsScopeSpecView};

/// Borrowed view over a [`SiftColSchema`] column/group descriptor.
#[derive(Copy, Clone, Debug)]
pub struct ColSchemaView<'a> {
    pub raw: &'a SiftColSchema,
    pub cols: &'a [SiftColDef],
    pub child_off: &'a [i16],
    pub children: &'a [i16],
}

impl<'a> ColSchemaView<'a> {
    /// Constructs a borrowed view over `schema`.
    ///
    /// # Safety
    /// `schema.cols` must be null or valid for `schema.ncols.max(0)` items; `schema.child_off`
    /// must be null or valid for `schema.ngroups + 1` items; `schema.children` must be null or
    /// valid for `child_off[ngroups]` items for `'a`.
    #[inline]
    pub unsafe fn from_ref(schema: &'a SiftColSchema) -> Self {
        let ncols = schema.ncols.max(0) as usize;
        let ngroups = schema.ngroups.max(0) as usize;
        let off_len = if schema.child_off.is_null() {
            0
        } else {
            ngroups.saturating_add(1)
        };
        // SAFETY: caller guarantees `child_off` is valid for `ngroups + 1` entries when non-null.
        let child_off = unsafe { opt_slice(schema.child_off, off_len) };
        let nchildren = child_off.last().copied().unwrap_or(0).max(0) as usize;
        Self {
            raw: schema,
            // SAFETY: caller guarantees `cols` is valid for `ncols`.
            cols: unsafe { opt_slice(schema.cols, ncols) },
            child_off,
            // SAFETY: caller guarantees `children` is valid for `nchildren`.
            children: unsafe { opt_slice(schema.children, nchildren) },
        }
    }

    /// Constructs a borrowed view from a nullable raw [`SiftColSchema`] pointer.
    ///
    /// # Safety
    /// If non-null, `schema` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(schema: *const SiftColSchema) -> Option<Self> {
        if schema.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `schema` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*schema) })
        }
    }

    /// Returns the child column indices for group `group`, or an empty slice if out of bounds.
    #[inline]
    pub fn group_children(&self, group: usize) -> &'a [i16] {
        let (Some(&lo), Some(&hi)) = (self.child_off.get(group), self.child_off.get(group + 1))
        else {
            return &[];
        };
        let (s, e) = (lo.max(0) as usize, hi.max(0) as usize);
        if e <= s {
            &[]
        } else {
            self.children.get(s..e).unwrap_or(&[])
        }
    }

    /// Returns the column descriptor at `idx`, if in bounds.
    #[inline]
    pub fn col(&self, idx: usize) -> Option<&'a SiftColDef> {
        self.cols.get(idx)
    }

    /// Returns the schema fingerprint hash.
    #[inline]
    pub fn hash(&self) -> u32 {
        self.raw.hash
    }

    /// Returns the number of column groups declared in the schema.
    #[inline]
    pub fn ngroups(&self) -> usize {
        self.raw.ngroups.max(0) as usize
    }

    /// Returns the number of columns declared in the schema.
    #[inline]
    pub fn ncols(&self) -> usize {
        self.cols.len()
    }
}

/// Borrowed view over a [`SiftRsScopeSpecView`] scope specification.
#[derive(Copy, Clone, Debug)]
pub struct ColSpecView<'a> {
    pub raw: &'a SiftRsScopeSpecView,
    pub key_name: &'a [u8],
    pub fk: &'a [u8],
    pub raw_text: &'a [u8],
    pub rel: SiftRsScopeRelView,
    pub joined: Option<SiftRsScopeRelView>,
    pub via: Option<SiftRsScopeRelView>,
    pub ncols: u32,
    pub max_multiplicity: f64,
}

impl<'a> ColSpecView<'a> {
    /// Constructs a borrowed view over `spec`.
    ///
    /// # Safety
    /// All non-null C-string pointers on `spec` must be valid NUL-terminated strings for `'a`.
    #[inline]
    pub unsafe fn from_ref(spec: &'a SiftRsScopeSpecView) -> Self {
        Self {
            raw: spec,
            // SAFETY: caller guarantees `key_name` is null or a valid C-string for `'a`.
            key_name: unsafe { cstr_bytes(spec.key_name) },
            // SAFETY: caller guarantees `fk` is null or a valid C-string for `'a`.
            fk: unsafe { cstr_bytes(spec.fk) },
            // SAFETY: caller guarantees `raw_text` is null or a valid C-string for `'a`.
            raw_text: unsafe { cstr_bytes(spec.raw_text) },
            rel: spec.rel,
            joined: spec.has_joined.then_some(spec.joined),
            via: spec.has_via.then_some(spec.via),
            ncols: spec.ncols,
            max_multiplicity: spec.max_multiplicity,
        }
    }

    /// Constructs a borrowed view from a nullable raw [`SiftRsScopeSpecView`] pointer.
    ///
    /// # Safety
    /// If non-null, `spec` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(spec: *const SiftRsScopeSpecView) -> Option<Self> {
        if spec.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `spec` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*spec) })
        }
    }

    /// Returns `true` if this scope spec joins a secondary relation.
    #[inline]
    pub fn has_joined(&self) -> bool {
        self.joined.is_some()
    }

    /// Returns `true` if this scope spec routes through a bridge (`via`) relation.
    #[inline]
    pub fn has_via(&self) -> bool {
        self.via.is_some()
    }

    /// Returns `true` if `key_name` is non-empty.
    #[inline]
    pub fn has_key_name(&self) -> bool {
        !self.key_name.is_empty()
    }
}

/// Borrowed view over a [`CSiftShredSpec`] JSONB shred specification.
#[derive(Copy, Clone, Debug)]
pub struct ShredSpecView<'a> {
    pub raw: &'a CSiftShredSpec,
    pub cols: &'a [CSiftShredColDef],
    pub groups: &'a [CSiftShredGroupDef],
    pub root: Option<&'a CSiftShredNode>,
    pub fingerprint: u64,
}

impl<'a> ShredSpecView<'a> {
    /// Constructs a borrowed view over `spec`.
    ///
    /// # Safety
    /// `spec.cols` must be null or valid for `spec.ncols`, `spec.groups` for `spec.ngroups`,
    /// and `spec.root` null or valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(spec: &'a CSiftShredSpec) -> Self {
        Self {
            raw: spec,
            // SAFETY: caller guarantees `cols` is valid for `ncols`.
            cols: unsafe { opt_slice(spec.cols, spec.ncols.max(0) as usize) },
            // SAFETY: caller guarantees `groups` is valid for `ngroups`.
            groups: unsafe { opt_slice(spec.groups, spec.ngroups.max(0) as usize) },
            // SAFETY: caller guarantees `root` is null or valid for `'a`.
            root: unsafe { spec.root.as_ref() },
            fingerprint: spec.fingerprint,
        }
    }

    /// Constructs a borrowed view from a nullable raw [`CSiftShredSpec`] pointer.
    ///
    /// # Safety
    /// If non-null, `spec` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(spec: *const CSiftShredSpec) -> Option<Self> {
        if spec.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `spec` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*spec) })
        }
    }
}

/// Borrowed view over a [`CSiftShredNode`] tree node and its members slice.
#[derive(Copy, Clone, Debug)]
pub struct ShredNodeView<'a> {
    pub raw: &'a CSiftShredNode,
    pub members: &'a [CSiftShredMember],
    pub elem: Option<&'a CSiftShredNode>,
}

impl<'a> ShredNodeView<'a> {
    /// Constructs a borrowed view over `node`.
    ///
    /// # Safety
    /// `node.members` must be null or valid for `node.nmembers.max(0)` items, and `node.elem`
    /// null or valid for `'a`.
    #[inline]
    pub unsafe fn from_ref(node: &'a CSiftShredNode) -> Self {
        Self {
            raw: node,
            // SAFETY: caller guarantees `members` is valid for `nmembers`.
            members: unsafe { opt_slice(node.members, node.nmembers.max(0) as usize) },
            // SAFETY: caller guarantees `elem` is null or valid for `'a`.
            elem: unsafe { node.elem.as_ref() },
        }
    }

    /// Constructs a borrowed view from a nullable raw [`CSiftShredNode`] pointer.
    ///
    /// # Safety
    /// If non-null, `node` must satisfy [`Self::from_ref`].
    #[inline]
    pub unsafe fn from_raw(node: *const CSiftShredNode) -> Option<Self> {
        if node.is_null() {
            None
        } else {
            // SAFETY: caller guarantees `node` is valid for `'a`.
            Some(unsafe { Self::from_ref(&*node) })
        }
    }
}
