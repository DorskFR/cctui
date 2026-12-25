//! The search language: every well-formed expression up to six words, every form a field filter
//! can be written in, and any text at all without a panic.

use super::ast::{Filter, FilterOp, Node};
use super::{FIELDS, FieldType, MAX_DEPTH, parse, resolve};

/// The answers for the four cases of "a holds, b holds", one bit each.
type Truth = u8;
const A: Truth = 0b1100;
const B: Truth = 0b1010;
const EVERYTHING: Truth = 0b1111;

/// Every expression of exactly `n` words, by the rule: OR binds loosest, then AND, written or
/// not, then NOT.
struct Grammar {
    or: Vec<Vec<(String, Truth)>>,
    and: Vec<Vec<(String, Truth)>>,
    unary: Vec<Vec<(String, Truth)>>,
}

impl Grammar {
    fn up_to(max: usize) -> Self {
        let mut g = Self { or: vec![vec![]], and: vec![vec![]], unary: vec![vec![]] };
        for n in 1..=max {
            let mut unary = Vec::new();
            if n == 1 {
                unary.extend([("a".to_owned(), A), ("b".to_owned(), B)]);
            } else {
                unary.extend(
                    g.unary[n - 1].iter().map(|(t, v)| (format!("NOT {t}"), !v & EVERYTHING)),
                );
            }
            if n > 2 {
                unary.extend(g.or[n - 2].iter().map(|(t, v)| (format!("({t} )"), *v)));
            }
            g.unary.push(unary);
            let mut and = g.unary[n].clone();
            let mut or = Vec::new();
            for i in 1..n {
                let pairs = |joined: &str, l: &[(String, Truth)], r: &[(String, Truth)]| {
                    let mut out = Vec::new();
                    for (a, x) in l {
                        out.extend(r.iter().map(|(b, y)| (format!("{a} {joined}{b}"), *x, *y)));
                    }
                    out
                };
                let all = |list: Vec<(String, Truth, Truth)>| {
                    list.into_iter().map(|(t, x, y)| (t, x & y))
                };
                and.extend(all(pairs("", &g.unary[i], &g.and[n - i])));
                if n - i > 1 {
                    let spelled = if n % 2 == 0 { "AND " } else { "&& " };
                    and.extend(all(pairs(spelled, &g.unary[i], &g.and[n - i - 1])));
                    let spelled = if n % 2 == 0 { "OR " } else { "|| " };
                    or.extend(
                        pairs(spelled, &g.and[i], &g.or[n - i - 1])
                            .into_iter()
                            .map(|(t, x, y)| (t, x | y)),
                    );
                }
            }
            or.extend(and.iter().cloned());
            g.and.push(and);
            g.or.push(or);
        }
        g
    }
}

fn meaning(node: &Node) -> Truth {
    match node {
        Node::Text { value, .. } if value == "a" => A,
        Node::Text { value, .. } if value == "b" => B,
        Node::Not { child } => !meaning(child) & EVERYTHING,
        Node::And { children } => children.iter().fold(EVERYTHING, |v, c| v & meaning(c)),
        Node::Or { children } => children.iter().fold(0, |v, c| v | meaning(c)),
        other => panic!("{other:?} in an expression over a and b"),
    }
}

#[test]
fn an_expression_means_what_its_grammar_says() {
    let grammar = Grammar::up_to(6);
    let mut cases = 0;
    for (text, want) in grammar.or.iter().flatten() {
        cases += 1;
        assert_eq!(meaning(&parse(text)), *want, "{text}");
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Name or alias, operator, value and negation: every combination gives the one filter it says.
#[test]
fn a_filter_is_read_the_same_in_every_spelling() {
    let values: [(&str, &[&str]); 9] = [
        ("x", &["x"]),
        ("\"a b\"", &["a b"]),
        ("x,z", &["x", "z"]),
        ("\"x,z\"", &["x,z"]),
        ("x,\" b c \",", &["x", "b c"]),
        ("pre\"fix\"", &["prefix"]),
        ("On", &["On"]),
        ("", &[]),
        ("\"\"", &[]),
    ];
    let mut cases = 0;
    for field in FIELDS {
        for name in field.aliases.iter().chain([&field.name]) {
            assert_eq!(resolve(name).map(|f| f.name), Some(field.name));
            for (written, list) in values {
                let list: Vec<String> = list
                    .iter()
                    .map(|v| match field.ty {
                        FieldType::Bool => (*v == "On").to_string(),
                        _ => (*v).to_owned(),
                    })
                    .collect();
                for (operator, negated) in [
                    ("=", false),
                    (":", false),
                    ("!=", true),
                    ("!:", true),
                    (" in (", false),
                    (" IN (", false),
                ] {
                    for (prefix, flips) in [
                        ("", false),
                        ("-", true),
                        ("not:", true),
                        ("--", false),
                        ("NOT ", true),
                        ("not -", false),
                    ] {
                        let in_list = operator.ends_with('(');
                        if in_list && (prefix.ends_with(['-', ':'])) {
                            continue; // a list is announced by the bare name alone
                        }
                        cases += 1;
                        let close = if in_list { ")" } else { "" };
                        let text = format!("{prefix}{name}{operator}{written}{close}");
                        let op = if in_list || list.len() > 1 {
                            FilterOp::In
                        } else if operator == "=" {
                            FilterOp::Eq
                        } else {
                            field.default_op
                        };
                        let filter =
                            Filter { field: field.name.to_owned(), op, values: list.clone() };
                        let filter = Node::Filter { filter };
                        let want = match (list.is_empty(), negated != flips) {
                            (true, _) => Node::Empty,
                            (_, false) => filter,
                            (_, true) => Node::Not { child: Box::new(filter) },
                        };
                        let got = parse(&text);
                        if negated && flips && !list.is_empty() {
                            let Node::Not { child } = &got else { panic!("{text}: {got:?}") };
                            assert!(
                                matches!(&**child, Node::Not { child } if **child == want),
                                "{text}"
                            );
                        } else {
                            assert_eq!(got, want, "{text}");
                        }
                    }
                }
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Any three of the characters the language gives a meaning: never a panic, and between quotes
/// always one phrase, word for word.
#[test]
fn any_text_is_read_and_a_quoted_one_word_for_word() {
    let parts = ["a", "\"", "(", ")", "-", ":", "!=", ",", " ", "not:", "OR ", "tag"];
    let mut cases = 0;
    for len in 0..=3_u32 {
        for n in 0..parts.len().pow(len) {
            cases += 1;
            let text: String =
                (0..len).map(|i| parts[n / parts.len().pow(i) % parts.len()]).collect();
            let _ = parse(&text);
            if !text.contains('"') {
                let want = if text.trim().is_empty() { vec![] } else { vec![(text.clone(), true)] };
                let node = parse(&format!("\"{text}\""));
                let got: Vec<_> =
                    node.free_text_leaves().into_iter().map(|(v, p)| (v.to_owned(), p)).collect();
                assert_eq!(got, want, "{text:?}");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

#[test]
fn words_stay_words() {
    for (text, want) in [
        ("foo:bar", &[("foo:bar", false)][..]),
        ("*hook", &[("*hook", false)]),
        ("pre\"fix\"", &[("prefix", true)]),
        ("\"machine:dev1\"", &[("machine:dev1", true)]),
        ("machine:dev1 hook \"a b\" -c", &[("hook", false), ("a b", true), ("c", false)]),
        ("tag in (a, b) hook", &[("hook", false)]),
        ("- x", &[("-", false), ("x", false)]),
        ("AND OR keyword", &[("keyword", false)]),
        ("( keyword AND", &[("keyword", false)]),
        (") keyword", &[("keyword", false)]),
    ] {
        assert_eq!(parse(text).free_text_leaves(), want, "{text}");
        let terms: Vec<_> = want.iter().map(|(v, _)| (*v).to_owned()).collect();
        assert_eq!(parse(text).free_text_terms(), terms);
    }
    let list = Filter {
        field: "tag".to_owned(),
        op: FilterOp::In,
        values: ["a", "b c", "d"].map(str::to_owned).into(),
    };
    assert_eq!(parse("tag in (a, \"b c\" d)"), Node::Filter { filter: list });
    for nothing in ["", "  ", ")))", "AND", "NOT", "()"] {
        assert!(parse(nothing).is_empty(), "{nothing:?}");
    }
}

fn depth(node: &Node) -> usize {
    match node {
        Node::Not { child } => 1 + depth(child),
        Node::And { children } | Node::Or { children } => {
            1 + children.iter().map(depth).max().unwrap_or(0)
        }
        _ => 1,
    }
}

#[test]
fn endless_nesting_fits_a_small_stack() {
    let read = || {
        let text = |v: &str| Node::Text { value: v.to_owned(), phrase: false };
        let not = |n| Node::Not { child: Box::new(n) };
        let many = |s: &str, n| s.repeat(n);
        let open = many("(", 100_000);
        assert!(parse(&open).is_empty());
        assert_eq!(parse(&format!("{open}x{}", many(")", 100_000))), text("x"));
        let nested = format!("{}a OR b{}", many("(a AND ", 10_000), many(")", 10_000));
        let deep = depth(&parse(&nested));
        assert!((MAX_DEPTH..=3 * (MAX_DEPTH + 2)).contains(&deep), "{deep}");
        assert!(parse(&many("NOT ", 50_000)).is_empty());
        assert!(parse(&many("NOT AND ", 50_000)).is_empty());
        for word in ["NOT ", "not:", "-"] {
            assert_eq!(parse(&format!("{}x", many(word, 50_000))), text("x"));
            assert_eq!(parse(&format!("{}x", many(word, 50_001))), not(text("x")));
        }
    };
    std::thread::Builder::new().stack_size(256 * 1024).spawn(read).unwrap().join().unwrap();
}

#[test]
fn adapter_enum_accepts_every_harness() {
    let def = resolve("adapter").unwrap();
    for adapter in cctui_proto::adapter::KNOWN_ADAPTERS {
        assert!(def.enum_values.contains(&adapter), "{adapter}");
    }
    assert_eq!(def.enum_values.len(), cctui_proto::adapter::KNOWN_ADAPTERS.len());
}
