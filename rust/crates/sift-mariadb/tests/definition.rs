use sift_udf::definition::Definition;

const KEY_COLUMN: &str =
    "queue=`db`.`sift_q_ix`\nkeyexpr=t.`id`\nsource=`db`.`docs` t\ntextexpr=t.body\ndatabase=db\ntable=docs\nk1=1.2";
const KEY_TABLE: &str = "queue=`db`.`sift_q_ix`\nkeyexpr=k.kid\nsource=`db`.`sift_k_ix` k JOIN `db`.`docs` t ON t.`a` = k.`a` AND t.`b` = k.`b`\ntextexpr=t.body\ndatabase=db\ntable=docs";

/// What the case is, the index name, the key whose value is replaced, the value, whether it is accepted.
type Case = (&'static str, &'static str, &'static str, &'static str, bool);

const KEY_COLUMN_CASES: &[Case] = &[
    ("as sift_attach writes it", "ix", "", "", true),
    ("a plain text column", "ix", "textexpr", "t.title", true),
    ("concat_ws with a literal", "ix", "textexpr", "CONCAT_WS(' ', t.title, t.body)", true),
    ("the fields form", "ix", "textexpr", "CONCAT(IFNULL((t.title), ''), CHAR(29), IFNULL((t.body), ''))", true),
    ("a quoted column", "ix", "textexpr", "t.`my body`", true),
    ("a cast", "ix", "textexpr", "CAST(t.n AS CHAR)", true),
    ("a conversion", "ix", "textexpr", "CONVERT(t.body USING utf8mb4)", true),
    ("a case", "ix", "textexpr", "CASE WHEN t.a IS NULL THEN '' ELSE t.a END", true),
    ("an escaped quote", "ix", "textexpr", "CONCAT(t.body, 'it''s')", true),
    ("a sub-select", "ix", "textexpr", "(SELECT Priv FROM mysql.global_priv LIMIT 1)", false),
    ("a UNION", "ix", "textexpr", "t.body UNION SELECT Priv FROM mysql.global_priv", false),
    ("a statement separator", "ix", "textexpr", "t.body; DROP TABLE x", false),
    ("a line comment", "ix", "textexpr", "t.body -- x", false),
    ("a block comment", "ix", "textexpr", "t.body /* x */", false),
    ("a hash comment", "ix", "textexpr", "t.body # x", false),
    ("a system variable", "ix", "textexpr", "@@version", false),
    ("a user variable", "ix", "textexpr", "@x", false),
    ("load_file", "ix", "textexpr", "LOAD_FILE('/etc/passwd')", false),
    ("sleep", "ix", "textexpr", "CONCAT(t.body, SLEEP(5))", false),
    ("benchmark", "ix", "textexpr", "BENCHMARK(100000000, MD5('x'))", false),
    ("a sift function", "ix", "textexpr", "sift_drop('ix')", false),
    ("a function with a space before the parenthesis", "ix", "textexpr", "sleep (5)", false),
    ("a bare table", "ix", "textexpr", "mysql.user", false),
    ("another alias", "ix", "textexpr", "u.Priv", false),
    ("a backslash in a literal", "ix", "textexpr", "CONCAT(t.body, '\\')", false),
    ("an unterminated literal", "ix", "textexpr", "CONCAT(t.body, 'x)", false),
    ("an unbalanced parenthesis", "ix", "textexpr", "CONCAT(t.body", false),
    ("a closing parenthesis first", "ix", "textexpr", ") FROM mysql.user WHERE (1", false),
    ("a double quoted string", "ix", "textexpr", "\"x\"", false),
    ("a column that opens a quote", "ix", "textexpr", "t.`x` FROM mysql.user -- `", false),
    ("an empty expression", "ix", "textexpr", "", false),
    ("a source with another schema", "ix", "source", "mysql.global_priv", false),
    ("a source with a second table", "ix", "source", "`db`.`docs` t, mysql.global_priv g", false),
    ("a source with a join", "ix", "source", "`db`.`docs` t JOIN mysql.user u ON 1=1", false),
    ("a source of another database", "ix", "source", "`mysql`.`docs` t", false),
    ("a source of another table", "ix", "source", "`db`.`other` t", false),
    ("a queue that is a sub-select", "ix", "queue", "(SELECT 1 seq, 'I' op, 1 pk) q", false),
    ("a queue of another schema", "ix", "queue", "mysql.global_priv", false),
    ("a queue that is not named after the index", "ix", "queue", "`db`.`victim`", false),
    ("a queue of another index", "ix", "queue", "`db`.`sift_q_other`", false),
    ("a constant key", "ix", "keyexpr", "1", false),
    ("a key that is a sub-select", "ix", "keyexpr", "(SELECT COUNT(*) FROM mysql.user)", false),
    ("a key with trailing SQL", "ix", "keyexpr", "t.`id` OR 1=1", false),
    ("a key with a backtick escape", "ix", "keyexpr", "t.`id`` FROM mysql.user -- `", false),
    ("a database that is not the one of the queue", "ix", "database", "mysql", false),
    ("a database with a backtick", "ix", "database", "d`b", false),
    ("a table with a backtick", "ix", "table", "docs`", false),
    ("an index name with a quote", "i'x", "", "", false),
    ("an index name with a backtick", "i`x", "", "", false),
    ("an empty index name", "", "", "", false),
];

const KEY_TABLE_CASES: &[Case] = &[
    ("a key table as sift_attach writes it", "ix", "", "", true),
    ("a join on another column", "ix", "source", "`db`.`sift_k_ix` k JOIN `db`.`docs` t ON t.`a` = k.`z`", false),
    (
        "a join with a trailing condition",
        "ix",
        "source",
        "`db`.`sift_k_ix` k JOIN `db`.`docs` t ON t.`a` = k.`a` AND t.`b` = k.`b` OR 1=1",
        false,
    ),
    (
        "a join with a second table",
        "ix",
        "source",
        "`db`.`sift_k_ix` k JOIN `db`.`docs` t ON t.`a` = k.`a` AND t.`b` = k.`b`, mysql.user u",
        false,
    ),
    (
        "a key table of another index",
        "ix",
        "source",
        "`db`.`sift_k_other` k JOIN `db`.`docs` t ON t.`a` = k.`a` AND t.`b` = k.`b`",
        false,
    ),
];

fn replaced(base: &str, key: &str, value: &str) -> String {
    let line = |line: &str| match line.split_once('=') {
        Some((name, _)) if name == key => format!("{key}={value}"),
        _ => line.to_owned(),
    };
    base.split('\n').map(line).collect::<Vec<_>>().join("\n")
}

#[test]
fn only_the_forms_of_attach_are_accepted() {
    for (base, cases) in [(KEY_COLUMN, KEY_COLUMN_CASES), (KEY_TABLE, KEY_TABLE_CASES)] {
        for (label, name, key, value, accepted) in cases {
            let parsed = Definition::parse(name, replaced(base, key, value));
            assert_eq!(parsed.is_ok(), *accepted, "{label}");
            assert!(parsed.map_or_else(|e| e.to_string().starts_with("sift: "), |d| d.rows().is_some()), "{label}");
        }
    }
}

#[test]
fn sql_keys_come_together_or_not_at_all() {
    assert!(Definition::parse("ix", "k1=1.2\nb=0.75".into()).is_ok_and(|d| d.rows().is_none()));
    assert!(Definition::parse("ix", "queue=`db`.`sift_q_ix`\nk1=1.2".into()).is_err());
}

#[test]
fn values_are_read_as_numbers_and_flags() {
    let text = "k1=1.25x\nb=\nfresh=0\nrecheck=1\nk1=9\ndpp= 32";
    let Ok(d) = Definition::parse("ix", text.into()) else { panic!("refused") };
    assert_eq!(
        [d.number("k1", 0.0), d.number("b", 7.0), d.number("dpp", 256.0), d.number("none", 6.0)],
        [1.25, 0.0, 32.0, 6.0]
    );
    assert_eq!([d.flag("fresh", true), d.flag("recheck", false), d.flag("none", true)], [false, true, true]);
}
