use sift_col_am::relopts::COL_RELOPTS;
use std::collections::HashSet;

#[test]
fn col_relopts_have_unique_names_and_valid_bounds() {
    assert!(!COL_RELOPTS.is_empty());
    let mut names = HashSet::new();
    for spec in COL_RELOPTS {
        let name = spec.name.to_str().expect("UTF-8 relopt name");
        let desc = spec.desc.to_str().expect("UTF-8 relopt desc");
        assert!(!name.is_empty());
        assert!(!desc.is_empty());
        assert!(names.insert(name), "duplicate relopt name: {name}");
        match spec.kind {
            0 => {
                assert!(spec.min_int <= spec.default_int);
                assert!(spec.default_int <= spec.max_int);
            }
            1 => {
                assert!(spec.min_real <= spec.default_real);
                assert!(spec.default_real <= spec.max_real);
            }
            2 | 3 | 4 | 5 => {}
            other => panic!("unexpected relopt kind {other} for {name}"),
        }
    }
}
