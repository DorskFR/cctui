use std::collections::HashSet;

use super::*;

/// Prints the count and shows the first mismatches.
fn settle(cases: usize, wrong: &[String]) {
    assert!(wrong.is_empty(), "{} of {cases}: {:#?}", wrong.len(), &wrong[..wrong.len().min(10)]);
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// Every filter with up to three categories hidden, or all but up to three, under each quick one.
fn filters() -> Vec<Filter> {
    let mut chosen: Vec<BTreeSet<Category>> = vec![BTreeSet::new()];
    for _ in 0..3 {
        let wider: Vec<BTreeSet<Category>> = chosen
            .iter()
            .flat_map(|set| {
                CATEGORIES.iter().map(|c| set.iter().copied().chain([*c]).collect::<BTreeSet<_>>())
            })
            .collect();
        chosen.extend(wider);
        chosen.sort();
        chosen.dedup();
    }
    let others: Vec<BTreeSet<Category>> = chosen
        .iter()
        .map(|set| CATEGORIES.iter().copied().filter(|c| !set.contains(c)).collect())
        .collect();
    chosen.extend(others);
    chosen
        .into_iter()
        .flat_map(|hidden| {
            [Quick::All, Quick::Assistant, Quick::User, Quick::Tools]
                .map(|quick| Filter { quick, hidden: hidden.clone() })
        })
        .collect()
}

/// A line shows when its category is not hidden and is in the quick filter's group. A filter comes
/// back from disk as it was, and two filters never share a key of the render cache. Hiding and
/// showing again changes nothing, and four steps of `f` lead back. Bound: 0 to 3 or 14 to 17 of the
/// 17 categories hidden, all four quick filters.
#[test]
fn a_filter_shows_what_it_says() {
    let filters = filters();
    let mut keys = HashSet::new();
    let (mut cases, mut wrong) = (0, Vec::new());
    for filter in &filters {
        let group: Vec<&str> = match filter.quick {
            Quick::All => CATEGORIES.iter().map(|c| c.as_str()).collect(),
            Quick::Assistant => vec!["assistant"],
            Quick::User => vec!["user", "context"],
            Quick::Tools => vec!["tool", "mcp", "server-tool", "result", "error"],
        };
        let back = Filter::from_persisted(filter.quick.as_str(), &filter.hidden_names());
        let mut stepped = filter.clone();
        (0..4).for_each(|_| stepped.cycle());
        let mut fine = back == *filter && stepped == *filter && keys.insert(filter.cache_key());
        for category in CATEGORIES {
            cases += 1;
            let shows = !filter.hidden.contains(category) && group.contains(&category.as_str());
            let mut other = filter.clone();
            other.toggle(*category);
            fine &= filter.shows(*category) == shows;
            fine &= other.hidden.contains(category) != filter.hidden.contains(category);
            other.toggle(*category);
            fine &= other == *filter;
        }
        let usual = filter.hidden.iter().map(|c| c.as_str()).eq(["mcp", "marker"]);
        let says = match (filter.quick, filter.hidden.len()) {
            (Quick::All, 0) => None,
            (Quick::All, _) if usual => None,
            (Quick::All, n) => Some(format!("{n} hidden")),
            (quick, 0) => Some(quick.as_str().to_owned()),
            (quick, n) => Some(format!("{} · {n} hidden", quick.as_str())),
        };
        if !fine || filter.summary() != says {
            wrong.push(format!("{filter:?}: {:?}", filter.summary()));
        }
    }
    settle(cases, &wrong);
}

/// Every name reads back as its own category or quick filter, nothing else reads as one, and an
/// unknown name on disk hides nothing. Bound: all names and four spellings of each.
#[test]
fn a_name_is_one_category() {
    let mut names = HashSet::new();
    let (mut cases, mut wrong) = (0, Vec::new());
    for category in CATEGORIES {
        let name = category.as_str();
        let own = names.insert(name) && names.insert(category.title());
        for (text, want) in [
            (name.to_owned(), Some(*category)),
            (format!("{name}s"), None),
            (format!(" {name}"), None),
            (name.to_uppercase(), None),
            (category.title().to_owned(), None),
        ] {
            cases += 1;
            let read = Filter::from_persisted("nonsense", std::slice::from_ref(&text));
            let hides = read.hidden.into_iter().collect::<Vec<_>>();
            let fine = read.quick == Quick::All && hides == want.into_iter().collect::<Vec<_>>();
            if !own || Category::parse(&text) != want || !fine {
                wrong.push(text);
            }
        }
    }
    for quick in ["all", "assistant", "user", "tools", "Tools", "tool", ""] {
        cases += 1;
        let known = ["all", "assistant", "user", "tools"].contains(&quick);
        if Quick::parse(quick).map(Quick::as_str) != known.then_some(quick) {
            wrong.push(quick.to_owned());
        }
    }
    settle(cases, &wrong);
}
