//! Borrowed views of the immutable JSONB shred tree.
use crate::host::types::{CSiftShredColDef, CSiftShredGroupDef, CSiftShredMember, CSiftShredNode, CSiftShredSpec};
use sift_pg_base::guard::opt_slice;

/// Borrowed view over a [`CSiftShredSpec`] JSONB shred specification.
#[derive(Copy, Clone, Debug)]
pub struct ShredSpecView<'a> {
    pub raw: &'a CSiftShredSpec,
    pub cols: &'a [CSiftShredColDef],
    groups: &'a [CSiftShredGroupDef],
    pub root: Option<&'a CSiftShredNode>,
    pub fingerprint: u64,
}

impl<'a> ShredSpecView<'a> {
    /// Constructs a borrowed view over `spec`.
    ///
    /// # Safety
    /// `spec.cols` must be null or valid for `spec.ncols`, `spec.groups` for `spec.ngroups`,
    /// and the group arrays and all reachable nodes must remain valid for `'a`.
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

    pub fn groups(&self) -> &'a [CSiftShredGroupDef] {
        self.groups
    }

    /// Returns the column indices belonging to group `g`, or an empty slice if out of bounds.
    #[inline]
    pub fn group_cols(&self, g: usize) -> &'a [core::ffi::c_int] {
        let Some(gd) = self.groups.get(g) else {
            return &[];
        };
        // SAFETY: `ShredSpecView::from_ref` guarantees every group's `cols` is valid for `ncols`.
        unsafe { opt_slice(gd.cols, gd.ncols.max(0) as usize) }
    }

    /// Returns the child group indices of group `g`, or an empty slice if out of bounds.
    #[inline]
    pub fn group_children(&self, g: usize) -> &'a [core::ffi::c_int] {
        let Some(gd) = self.groups.get(g) else {
            return &[];
        };
        // SAFETY: `ShredSpecView::from_ref` guarantees every group's `children` is valid for `nchildren`.
        unsafe { opt_slice(gd.children, gd.nchildren.max(0) as usize) }
    }
}

/// Borrowed view over a [`CSiftShredNode`] tree node and its members slice.
#[derive(Copy, Clone, Debug)]
pub struct ShredNodeView<'a> {
    pub raw: &'a CSiftShredNode,
    members: &'a [CSiftShredMember],
    elem: Option<&'a CSiftShredNode>,
}

impl<'a> ShredNodeView<'a> {
    /// Constructs a borrowed view over `node`.
    ///
    /// # Safety
    /// `node.members` must be null or valid for `node.nmembers.max(0)` items (each with valid
    /// `key[..len]` and `node` pointers), and `node.elem` null or valid for `'a`.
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

    pub fn members(&self) -> &'a [CSiftShredMember] {
        self.members
    }

    pub fn children(&self) -> impl Iterator<Item = Self> + 'a {
        // The immutable spec owns each member's subtree.
        self.members.iter().filter_map(|m| unsafe { m.node.as_ref().map(|node| Self::from_ref(node)) })
    }

    pub fn element(&self) -> Option<Self> {
        self.elem.map(|n| unsafe { Self::from_ref(n) })
    }

    /// Returns the key bytes of member `idx` of this object node.
    #[inline]
    pub fn member_key(&self, idx: usize) -> Option<&'a [u8]> {
        let m = self.members.get(idx)?;
        // SAFETY: `ShredNodeView::from_ref` guarantees member keys are valid for `m.len` bytes.
        Some(unsafe { opt_slice(m.key.cast::<u8>(), m.len.max(0) as usize) })
    }

    /// Binary-searches `self.members` (sorted by `(len, bytes)`) for `key`.
    pub fn find_member(&self, key: &[u8]) -> Option<&'a CSiftShredMember> {
        let idx = self
            .members
            .binary_search_by(|m| {
                // SAFETY: `ShredNodeView::from_ref` guarantees member keys are valid for `m.len` bytes.
                let mb = unsafe { opt_slice(m.key.cast::<u8>(), m.len.max(0) as usize) };
                sift_shred::jsonb::cmp_jsonb_key(mb, key)
            })
            .ok()?;
        self.members.get(idx)
    }
}
