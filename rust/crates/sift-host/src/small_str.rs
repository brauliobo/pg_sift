//! Zero-allocation inline small string (`SmallStr`) for PostgreSQL identifiers
//! (max `NAMEDATALEN - 1 = 63` bytes) with transparent heap fallback.

use core::borrow::Borrow;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::Deref;

const INLINE_CAP: usize = 63;

#[derive(Clone)]
enum Storage {
    Inline { buf: [u8; INLINE_CAP], len: u8 },
    Heap(String),
}

/// Small-buffer UTF-8 string storing up to 63 bytes inline on the stack.
#[derive(Clone)]
pub struct SmallStr(Storage);

impl Default for SmallStr {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SmallStr {
    #[inline]
    pub const fn new() -> Self {
        Self(Storage::Inline {
            buf: [0; INLINE_CAP],
            len: 0,
        })
    }

    #[inline]
    pub fn from_str_lossy_bytes(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::new();
        }
        if bytes.len() <= INLINE_CAP && bytes.is_ascii() {
            let mut buf = [0u8; INLINE_CAP];
            buf[..bytes.len()].copy_from_slice(bytes);
            return Self(Storage::Inline {
                buf,
                len: bytes.len() as u8,
            });
        }
        match core::str::from_utf8(bytes) {
            Ok(s) => Self::from_str_checked(s),
            Err(_) => Self(Storage::Heap(String::from_utf8_lossy(bytes).into_owned())),
        }
    }

    #[inline]
    fn from_str_checked(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self(Storage::Inline {
                buf,
                len: bytes.len() as u8,
            })
        } else {
            Self(Storage::Heap(s.to_owned()))
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Storage::Inline { buf, len } => &buf[..usize::from(*len)],
            Storage::Heap(s) => s.as_bytes(),
        }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Storage::Inline { buf, len } => {
                core::str::from_utf8(&buf[..usize::from(*len)]).unwrap_or("")
            }
            Storage::Heap(s) => s.as_str(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_bytes().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Deref for SmallStr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for SmallStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for SmallStr {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for SmallStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for SmallStr {}

impl PartialEq<str> for SmallStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for SmallStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<String> for SmallStr {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<SmallStr> for String {
    #[inline]
    fn eq(&self, other: &SmallStr) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<SmallStr> for &str {
    #[inline]
    fn eq(&self, other: &SmallStr) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Hash for SmallStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl fmt::Debug for SmallStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for SmallStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl From<&str> for SmallStr {
    #[inline]
    fn from(s: &str) -> Self {
        Self::from_str_checked(s)
    }
}

impl From<String> for SmallStr {
    #[inline]
    fn from(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            Self::from_str_checked(&s)
        } else {
            Self(Storage::Heap(s))
        }
    }
}

impl From<SmallStr> for String {
    #[inline]
    fn from(s: SmallStr) -> Self {
        match s.0 {
            Storage::Inline { .. } => s.as_str().to_owned(),
            Storage::Heap(v) => v,
        }
    }
}
