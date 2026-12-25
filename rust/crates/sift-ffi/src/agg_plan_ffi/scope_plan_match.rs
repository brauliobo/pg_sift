//! Static C-string refusal helpers for scope planning (`plan_core` & `match_core`).

use core::ffi::c_char;

use sift_scope_plan::match_core::{
    WHY_ARM_KEY_TWICE, WHY_COLUMNS, WHY_JOIN, WHY_NOT_INNER_OR_SEMI, WHY_NOT_PLAIN_ARM,
    WHY_ONE_OF_TWO, WHY_VIEW_CHILD_SAMPLE,
};
use sift_scope_plan::plan_core::topk_refusal_why;

pub(crate) fn static_cstr(s: &'static str) -> *const c_char {
    match s {
        x if x == WHY_COLUMNS => {
            c"the union projects other columns than the member and the key of the pairs".as_ptr()
        }
        x if x == WHY_JOIN => {
            c"the select of the joined path does not join its groups to the relation of their member by the group column".as_ptr()
        }
        x if x == WHY_NOT_PLAIN_ARM => {
            c"an arm of the union is not a plain select: it has DISTINCT, GROUP BY, LIMIT, an aggregate, a sub-select or a join that is not an inner join".as_ptr()
        }
        x if x == WHY_ARM_KEY_TWICE => c"an arm of the union binds the scope key twice".as_ptr(),
        x if x == WHY_ONE_OF_TWO => {
            c"the pairs of the scope are the union of two paths: a join to one of its relations is not the pair set".as_ptr()
        }
        x if x == WHY_VIEW_CHILD_SAMPLE => {
            c"the view over the scope relation reads its child tables or a sample of it: their rows are rows of the join, not pairs".as_ptr()
        }
        x if x == WHY_NOT_INNER_OR_SEMI => {
            c"the scope relation is not joined by an inner or semi join (IN, EXISTS)".as_ptr()
        }
        "the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group" => {
            c"the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group".as_ptr()
        }
        "the sub-select is not a union of two selects" => {
            c"the sub-select is not a union of two selects".as_ptr()
        }
        "a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION" => {
            c"a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION".as_ptr()
        }
        "an arm of the union does not bind the scope key" => {
            c"an arm of the union does not bind the scope key".as_ptr()
        }
        "the arms of the union bind different keys" => {
            c"the arms of the union bind different keys".as_ptr()
        }
        "the scope key is not bound by an equality or an IN list of constants or parameters" => {
            c"the scope key is not bound by an equality or an IN list of constants or parameters"
                .as_ptr()
        }
        "the newest rows are read from the ring of one scope key: a list of keys runs the join" => {
            c"the newest rows are read from the ring of one scope key: a list of keys runs the join"
                .as_ptr()
        }
        "the newest rows of a key are read from its ring alone: a condition on the facts runs the join" => {
            c"the newest rows of a key are read from its ring alone: a condition on the facts runs the join".as_ptr()
        }
        "the ORDER BY is not a leaf the scope keeps a ring of, newest first" => {
            c"the ORDER BY is not a leaf the scope keeps a ring of, newest first".as_ptr()
        }
        "a window of the facts is read from the ring of their time leaf alone" => {
            c"a window of the facts is read from the ring of their time leaf alone".as_ptr()
        }
        "the second ORDER BY column is not an integer or a time that is never NULL" => {
            c"the second ORDER BY column is not an integer or a time that is never NULL".as_ptr()
        }
        _ => c"the statement returns a column the scan does not decode as it is stored".as_ptr(),
    }
}

pub(crate) fn sift_rs_scope_plan_topk_why(code: u8) -> *const c_char {
    static_cstr(topk_refusal_why(code))
}

pub(crate) fn sift_rs_scope_match_why(code: u8) -> *const c_char {
    let s = match code {
        0 => WHY_COLUMNS,
        1 => WHY_JOIN,
        2 => WHY_NOT_PLAIN_ARM,
        3 => WHY_ARM_KEY_TWICE,
        4 => WHY_ONE_OF_TWO,
        5 => WHY_VIEW_CHILD_SAMPLE,
        _ => WHY_NOT_INNER_OR_SEMI,
    };
    static_cstr(s)
}
