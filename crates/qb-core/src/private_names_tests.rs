use super::*;
use std::collections::BTreeSet;

/// Beside the test binary: private files are refused below a shared `/tmp`.
fn new_home() -> tempfile::TempDir {
    let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
    qb_testkit::fixture::home_in(exe.parent().unwrap()).unwrap()
}

fn assign_all(home: &Path, names: &[&str]) -> Vec<String> {
    let labels = assign(home, names);
    for (name, label) in names.iter().zip(&labels) {
        let shown = label.chars().filter(|c| !"*@".contains(*c)).count();
        assert!(shown <= Name::of(name).budget(), "{name} {label}");
        assert!(fits(label, &Name::of(name)), "{name} {label}");
    }
    labels
}

#[test]
fn the_users_example_is_told_apart_by_the_differing_part() {
    let names = ["abc123", "abc456", "def123", "def456"].map(|n| format!("{n}@example.test"));
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    for _ in 0..50 {
        let home = new_home();
        let labels = assign_all(home.path(), &names);
        for (i, label) in labels.iter().enumerate() {
            // Two characters of six: the first, and one of the digits.
            assert_eq!(label.chars().filter(|c| *c != '*').count(), 2, "{label}");
            for (j, other) in names.iter().enumerate() {
                assert_eq!(fits(label, &Name::of(other)), i == j, "{label} {other}");
            }
        }
    }
}

#[test]
fn a_label_stays_whatever_joins_leaves_or_returns() {
    let home = new_home();
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    // Every later account looks like the first and differs in one more place:
    // choosing again each time would show all of it.
    let first = "abcdefghi@example.test";
    let mut present = vec![first.to_owned()];
    for i in 0..9 {
        let mut like: Vec<char> = first.chars().collect();
        like[i] = 'z';
        present.truncate(1);
        present.push(like.into_iter().collect());
        let names: Vec<&str> = present.iter().map(String::as_str).collect();
        for (name, label) in names.iter().zip(assign_all(home.path(), &names)) {
            assert_eq!(seen.entry((*name).into()).or_insert(label.clone()), &label);
        }
        if i == 4 {
            assert!(assign_all(home.path(), &[&present[1]]).len() == 1);
        }
    }
    assert_eq!(assign(home.path(), &[first])[0], seen[first]);
    assert_eq!(saved(home.path(), &[first])[0], seen[first]);
    let file = std::fs::read_to_string(home.path().join(FILE)).unwrap();
    assert!(!file.contains("abcdefghi"), "{file}");
}

#[test]
fn the_gate_holds_when_characters_cannot_tell_names_apart() {
    let home = new_home();
    // 81 names over 3 letters: more than two shown characters can separate.
    let names: Vec<String> = (0..81)
        .map(|n| {
            let digit = |k: u32| char::from(b'a' + (n / 3u32.pow(k) % 3) as u8);
            format!("x{}{}{}{}y", digit(0), digit(1), digit(2), digit(3))
        })
        .collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let labels = assign_all(home.path(), &names);
    assert!(labels.iter().collect::<BTreeSet<_>>().len() < names.len());
    for (name, label) in ["a@b.test", "jo@b.test", "", "@"]
        .iter()
        .zip(assign(home.path(), &["a@b.test", "jo@b.test", "", "@"]))
    {
        assert!(matches!(label.as_str(), HIDDEN | ""), "{name} {label}");
    }
}

#[test]
fn a_domain_character_shows_only_for_the_same_name_elsewhere() {
    let home = new_home();
    let labels = assign_all(
        home.path(),
        &["sample@one.test", "sample@two.test", "other@one.test"],
    );
    assert!(labels[0].starts_with("s***@") && labels[1].starts_with("s***@"));
    assert_ne!(labels[0], labels[1]);
    assert_eq!(labels[2], "o***");
    assert_eq!(assign(home.path(), &[" Sample@ONE.test "])[0], labels[0]);
}

#[test]
fn names_stay_hidden_when_the_labels_cannot_be_kept() {
    let home = new_home();
    std::fs::write(home.path().join(FILE), "{broken").unwrap();
    assert_eq!(assign(home.path(), &["sample@one.test"]), [HIDDEN]);
    assert_eq!(saved(home.path(), &["sample@one.test"]), [HIDDEN]);
    let kept = std::fs::read_to_string(home.path().join(FILE)).unwrap();
    assert_eq!(kept, "{broken", "a new file would give out new labels");
    let home = new_home();
    assert_eq!(saved(home.path(), &["sample@one.test"]), [HIDDEN]);
}

/// What one picture gives away beyond the characters on it. For every pair of
/// names in a small world, collect the names that could have produced the same
/// two labels: no hidden character may become certain.
#[test]
fn the_choice_itself_does_not_give_a_hidden_character_away() {
    const LETTERS: [char; 3] = ['a', 'b', 'c'];
    let world: Vec<String> = (0..243u32)
        .map(|n| {
            let tail: String = (0..5)
                .map(|k| LETTERS[(n / 3u32.pow(k) % 3) as usize])
                .collect();
            format!("a{tail}")
        })
        .collect();
    // Letters possible for each place of the first name, per picture.
    let mut possible: BTreeMap<(String, String), [BTreeSet<char>; 6]> = BTreeMap::new();
    for a in &world {
        for b in &world {
            if a == b {
                continue;
            }
            // Both present from the start, or `b` joining later.
            let mut first = choices(a, &[b], &[]);
            first.extend(choices(a, &[], &[]));
            for la in first {
                for lb in choices(b, &[a], &[&la]) {
                    let places = possible.entry((la.clone(), lb)).or_default();
                    for (place, c) in places.iter_mut().zip(a.chars()) {
                        place.insert(c);
                    }
                }
            }
        }
    }
    assert!(!possible.is_empty());
    for ((la, lb), places) in possible {
        // Only letters the label places exactly may be settled: those before its
        // first stars and those after its last ones.
        let before = la.find('*').unwrap_or(la.len());
        let after = la.len() - la.rfind('*').map_or(0, |at| at + 1);
        for (i, place) in places.iter().enumerate() {
            if i < before || i >= places.len() - after {
                continue;
            }
            assert!(place.len() >= 2, "{la} {lb}: place {i} is {place:?}");
        }
    }
}
