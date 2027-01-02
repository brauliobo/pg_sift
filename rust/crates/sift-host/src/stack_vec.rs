//! Zero-dependency inline small-buffer vector (`StackVec<T, N>`).
//!
//! Stores up to `N` `Copy` elements inline on the stack (avoiding glibc `malloc`
//! churn on hot planner paths) and spills transparently to `Vec<T>` when `len > N`.

use core::ops::{Deref, DerefMut};

#[derive(Clone, Debug)]
enum Storage<T, const N: usize> {
    Inline { buf: [T; N], len: usize },
    Heap(Vec<T>),
}

/// Inline small-buffer vector that stores up to `N` elements on the stack and
/// spills to a heap `Vec<T>` if it grows beyond `N`.
#[derive(Clone, Debug)]
pub struct StackVec<T, const N: usize>(Storage<T, N>);

impl<T: Copy + Default, const N: usize> Default for StackVec<T, N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> StackVec<T, N> {
    #[inline]
    pub fn new() -> Self {
        Self(Storage::Inline { buf: [T::default(); N], len: 0 })
    }

    #[inline]
    pub fn with_capacity(cap: usize) -> Self {
        if cap <= N { Self::new() } else { Self(Storage::Heap(Vec::with_capacity(cap))) }
    }

    #[inline]
    pub fn from_slice(src: &[T]) -> Self {
        if src.len() <= N {
            let mut buf = [T::default(); N];
            buf[..src.len()].copy_from_slice(src);
            Self(Storage::Inline { buf, len: src.len() })
        } else {
            Self(Storage::Heap(src.to_vec()))
        }
    }

    /// Builds a `StackVec` of `len` elements by invoking `f(i)` for `0..len`.
    #[inline]
    pub fn from_fn(len: usize, mut f: impl FnMut(usize) -> T) -> Self {
        let mut out = Self::with_capacity(len);
        for i in 0..len {
            out.push(f(i));
        }
        out
    }

    /// Fallibly builds a `StackVec` of `len` elements by invoking `f(i)` for `0..len`.
    #[inline]
    pub fn try_from_fn<E>(len: usize, mut f: impl FnMut(usize) -> Result<T, E>) -> Result<Self, E> {
        let mut out = Self::with_capacity(len);
        for i in 0..len {
            out.push(f(i)?);
        }
        Ok(out)
    }
}

/// Emits standard PostgreSQL `List` default helper methods (`list_items`, `list_pair`,
/// and optionally `list_single` / `list_ints` / `list_oids`) inside an AST host trait.
#[macro_export]
macro_rules! pg_list_default_methods {
    (ref_items_pair $err:ty, $ptr:ty) => {
        #[inline]
        fn list_items(&self, l: $ptr) -> Result<$crate::StackVec<$ptr, 16>, $err> {
            let n = self.list_len(l)?;
            $crate::StackVec::try_from_fn(n, |i| self.list_nth(l, i))
        }

        #[inline]
        fn list_pair(&self, l: $ptr) -> Result<Option<($ptr, $ptr)>, $err> {
            if self.list_len(l)? != 2 {
                return Ok(None);
            }
            Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
        }
    };
    (mut_items_pair $err:ty, $ptr:ty) => {
        #[inline]
        fn list_items(&mut self, l: $ptr) -> Result<$crate::StackVec<$ptr, 16>, $err> {
            let n = self.list_len(l)?;
            $crate::StackVec::try_from_fn(n, |i| self.list_nth(l, i))
        }

        #[inline]
        fn list_pair(&mut self, l: $ptr) -> Result<Option<($ptr, $ptr)>, $err> {
            if self.list_len(l)? != 2 {
                return Ok(None);
            }
            Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
        }
    };
    (ref_single_pair $err:ty, $ptr:ty) => {
        #[inline]
        fn list_single(&self, l: $ptr) -> Result<Option<$ptr>, $err> {
            if self.list_len(l)? != 1 {
                return Ok(None);
            }
            Ok(Some(self.list_nth(l, 0)?))
        }

        #[inline]
        fn list_pair(&self, l: $ptr) -> Result<Option<($ptr, $ptr)>, $err> {
            if self.list_len(l)? != 2 {
                return Ok(None);
            }
            Ok(Some((self.list_nth(l, 0)?, self.list_nth(l, 1)?)))
        }
    };
    (ext_methods) => {
        #[inline]
        fn ext0(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], Self::Error> {
            self.ext(op, a, b, c, &[], &[], &mut [])
        }

        #[inline]
        fn ext1(&self, op: u32, a: u64) -> Result<u64, Self::Error> {
            Ok(self.ext0(op, a, 0, 0)?[0])
        }

        #[inline]
        fn ext2(&self, op: u32, a: u64, b: u64) -> Result<u64, Self::Error> {
            Ok(self.ext0(op, a, b, 0)?[0])
        }

        #[inline]
        fn ext_u64(&self, op: u32, a: u64, b: u64, c: i32) -> Result<u64, Self::Error> {
            Ok(self.ext0(op, a, b, c)?[0])
        }
    };
}

impl<T, const N: usize> StackVec<T, N> {
    #[inline]
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            Storage::Inline { buf, len } => &buf[..*len],
            Storage::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        match &mut self.0 {
            Storage::Inline { buf, len } => &mut buf[..*len],
            Storage::Heap(v) => v.as_mut_slice(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            Storage::Inline { len, .. } => *len,
            Storage::Heap(v) => v.len(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn is_spilled(&self) -> bool {
        matches!(self.0, Storage::Heap(_))
    }

    #[inline]
    pub fn clear(&mut self) {
        match &mut self.0 {
            Storage::Inline { len, .. } => *len = 0,
            Storage::Heap(v) => v.clear(),
        }
    }

    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        match &mut self.0 {
            Storage::Inline { len, .. } => {
                if new_len < *len {
                    *len = new_len;
                }
            }
            Storage::Heap(v) => v.truncate(new_len),
        }
    }
}

impl<T: Copy, const N: usize> StackVec<T, N> {
    #[cold]
    #[inline(never)]
    fn spill_with_extra(&mut self, extra: usize, f: impl FnOnce(&mut Vec<T>)) {
        let mut new_vec = match &mut self.0 {
            Storage::Heap(v) => {
                f(v);
                return;
            }
            Storage::Inline { buf, len } => {
                let mut v = Vec::with_capacity(len.saturating_add(extra).max(N.saturating_mul(2)));
                v.extend_from_slice(&buf[..*len]);
                v
            }
        };
        f(&mut new_vec);
        self.0 = Storage::Heap(new_vec);
    }

    #[inline]
    pub fn push(&mut self, value: T) {
        match &mut self.0 {
            Storage::Inline { buf, len } if *len < N => {
                buf[*len] = value;
                *len += 1;
            }
            Storage::Inline { .. } => {
                self.spill_with_extra(1, |v| v.push(value));
            }
            Storage::Heap(v) => v.push(value),
        }
    }

    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        match &mut self.0 {
            Storage::Inline { buf, len } => {
                if *len == 0 {
                    None
                } else {
                    *len -= 1;
                    Some(buf[*len])
                }
            }
            Storage::Heap(v) => v.pop(),
        }
    }

    #[inline]
    pub fn insert(&mut self, index: usize, value: T) {
        match &mut self.0 {
            Storage::Inline { buf, len } if *len < N => {
                assert!(index <= *len, "insertion index out of bounds");
                buf.copy_within(index..*len, index + 1);
                buf[index] = value;
                *len += 1;
            }
            Storage::Inline { .. } => {
                self.spill_with_extra(1, |v| v.insert(index, value));
            }
            Storage::Heap(v) => v.insert(index, value),
        }
    }

    #[inline]
    pub fn remove(&mut self, index: usize) -> T {
        match &mut self.0 {
            Storage::Inline { buf, len } => {
                assert!(index < *len, "removal index out of bounds");
                let val = buf[index];
                buf.copy_within(index + 1..*len, index);
                *len -= 1;
                val
            }
            Storage::Heap(v) => v.remove(index),
        }
    }

    #[inline]
    pub fn resize(&mut self, new_len: usize, value: T) {
        match &mut self.0 {
            Storage::Inline { buf, len } if new_len <= N => {
                if new_len > *len {
                    buf[*len..new_len].fill(value);
                }
                *len = new_len;
            }
            Storage::Inline { len, .. } => {
                let extra = new_len.saturating_sub(*len);
                self.spill_with_extra(extra, |v| v.resize(new_len, value));
            }
            Storage::Heap(v) => v.resize(new_len, value),
        }
    }

    #[inline]
    pub fn extend_from_slice(&mut self, other: &[T]) {
        match &mut self.0 {
            Storage::Inline { buf, len } if other.len() <= N - *len => {
                buf[*len..*len + other.len()].copy_from_slice(other);
                *len += other.len();
            }
            Storage::Inline { .. } => {
                self.spill_with_extra(other.len(), |v| v.extend_from_slice(other));
            }
            Storage::Heap(v) => v.extend_from_slice(other),
        }
    }

    #[inline]
    pub fn to_vec(&self) -> Vec<T> {
        self.as_slice().to_vec()
    }

    #[inline]
    pub fn into_vec(self) -> Vec<T> {
        match self.0 {
            Storage::Inline { buf, len } => buf[..len].to_vec(),
            Storage::Heap(v) => v,
        }
    }
}

impl<T, const N: usize> Deref for StackVec<T, N> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> DerefMut for StackVec<T, N> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, const N: usize> AsRef<[T]> for StackVec<T, N> {
    #[inline]
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, const N: usize> AsMut<[T]> for StackVec<T, N> {
    #[inline]
    fn as_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T: PartialEq, const N: usize, const M: usize> PartialEq<StackVec<T, M>> for StackVec<T, N> {
    #[inline]
    fn eq(&self, other: &StackVec<T, M>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq, const N: usize> Eq for StackVec<T, N> {}

impl<T: PartialEq, const N: usize> PartialEq<[T]> for StackVec<T, N> {
    #[inline]
    fn eq(&self, other: &[T]) -> bool {
        self.as_slice() == other
    }
}

impl<T: PartialEq, const N: usize> PartialEq<&[T]> for StackVec<T, N> {
    #[inline]
    fn eq(&self, other: &&[T]) -> bool {
        self.as_slice() == *other
    }
}

impl<T: PartialEq, const N: usize> PartialEq<Vec<T>> for StackVec<T, N> {
    #[inline]
    fn eq(&self, other: &Vec<T>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Default, const N: usize> FromIterator<T> for StackVec<T, N> {
    #[inline]
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut out = Self::with_capacity(lower);
        for item in iter {
            out.push(item);
        }
        out
    }
}

impl<T: Copy, const N: usize> Extend<T> for StackVec<T, N> {
    #[inline]
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        for item in iter {
            self.push(item);
        }
    }
}

/// Owning iterator for [`StackVec`] that avoids heap allocation when inline.
#[derive(Debug)]
pub enum IntoIter<T, const N: usize> {
    Inline { buf: [T; N], pos: usize, len: usize },
    Heap(std::vec::IntoIter<T>),
}

impl<T: Copy, const N: usize> Iterator for IntoIter<T, N> {
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        match self {
            Self::Inline { buf, pos, len } => {
                if *pos < *len {
                    let v = buf[*pos];
                    *pos += 1;
                    Some(v)
                } else {
                    None
                }
            }
            Self::Heap(it) => it.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.len();
        (rem, Some(rem))
    }
}

impl<T: Copy, const N: usize> DoubleEndedIterator for IntoIter<T, N> {
    #[inline]
    fn next_back(&mut self) -> Option<T> {
        match self {
            Self::Inline { buf, pos, len } => {
                if *pos < *len {
                    *len -= 1;
                    Some(buf[*len])
                } else {
                    None
                }
            }
            Self::Heap(it) => it.next_back(),
        }
    }
}

impl<T: Copy, const N: usize> ExactSizeIterator for IntoIter<T, N> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { pos, len, .. } => *len - *pos,
            Self::Heap(it) => it.len(),
        }
    }
}

impl<T: Copy, const N: usize> IntoIterator for StackVec<T, N> {
    type Item = T;
    type IntoIter = IntoIter<T, N>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            Storage::Inline { buf, len } => IntoIter::Inline { buf, pos: 0, len },
            Storage::Heap(v) => IntoIter::Heap(v.into_iter()),
        }
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a StackVec<T, N> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T, const N: usize> IntoIterator for &'a mut StackVec<T, N> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}
