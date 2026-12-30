#[derive(Debug, PartialEq, Eq)]
pub struct Candidate {
    pub elemtype: u32,
    pub collid: u32,
    pub vals: Vec<usize>,
    pub allow_null: bool,
}

#[derive(Debug)]
pub enum Restriction {
    Null,
    NotNull,
    NullComparison,
    Equal {
        elemtype: u32,
        collid: u32,
        vals: Vec<usize>,
    },
}

#[derive(Debug)]
pub struct Arm {
    attrs: Vec<Option<Candidate>>,
    empty: bool,
    safe: bool,
    exact: bool,
    limit: usize,
}

impl Arm {
    pub fn new(columns: usize, limit: usize, terms: usize) -> Self {
        Self {
            attrs: (0..columns).map(|_| None).collect(),
            empty: false,
            safe: true,
            exact: terms == 1,
            limit,
        }
    }

    pub fn unsupported(&mut self) {
        self.safe = false;
        self.exact = false;
    }

    pub fn constant(&mut self, rejects: bool) {
        self.empty |= rejects;
        self.exact = false;
    }

    pub fn restrict(&mut self, column: usize, restriction: Restriction) {
        let attr = &mut self.attrs[column];
        match restriction {
            Restriction::Null => {
                let key = attr.get_or_insert_with(|| Candidate {
                    elemtype: 0,
                    collid: 0,
                    vals: Vec::new(),
                    allow_null: true,
                });
                self.empty |= !key.allow_null;
            }
            Restriction::NotNull => {
                self.empty |= attr.as_ref().is_some_and(|key| key.allow_null);
                self.exact = false;
            }
            Restriction::NullComparison => self.empty = true,
            Restriction::Equal {
                elemtype,
                collid,
                vals,
            } => {
                if vals.is_empty() || attr.as_ref().is_some_and(|key| key.allow_null) {
                    self.empty = true;
                } else if vals.len() <= self.limit
                    && attr.as_ref().is_none_or(|key| vals.len() < key.vals.len())
                {
                    *attr = Some(Candidate {
                        elemtype,
                        collid,
                        vals,
                        allow_null: false,
                    });
                }
            }
        }
    }
}

impl Candidate {
    fn union(mut self, other: Self, limit: usize) -> Option<Self> {
        self.allow_null |= other.allow_null;
        if !other.vals.is_empty() {
            if self.vals.is_empty() {
                self.elemtype = other.elemtype;
                self.collid = other.collid;
            } else if self.elemtype != other.elemtype || self.collid != other.collid {
                return None;
            }
            if self.vals.len() + other.vals.len() > limit {
                return None;
            }
            self.vals.extend(other.vals);
        }
        Some(self)
    }
}

#[derive(Debug)]
pub struct Disjunction {
    pub candidates: Option<Vec<Option<Candidate>>>,
    pub empty: bool,
    pub exact: bool,
}

impl Default for Disjunction {
    fn default() -> Self {
        Self {
            candidates: None,
            empty: true,
            exact: true,
        }
    }
}

impl Disjunction {
    pub fn include(&mut self, arm: Arm) -> bool {
        if arm.empty {
            self.empty &= arm.safe;
            self.exact &= arm.safe;
            return true;
        }
        self.empty = false;
        self.exact &= arm.exact;
        let Some(keys) = &mut self.candidates else {
            self.candidates = Some(arm.attrs);
            return true;
        };
        for (key, next) in keys.iter_mut().zip(arm.attrs) {
            *key = key
                .take()
                .zip(next)
                .and_then(|(a, b)| a.union(b, arm.limit));
        }
        keys.iter().any(Option::is_some)
    }
}
