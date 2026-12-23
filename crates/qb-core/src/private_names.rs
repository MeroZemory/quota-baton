//! Account names for private mode (`[tray] private_names`).
//!
//! A name shows a few characters and hides the rest, and the shown part is what
//! tells it from the other accounts. Choosing that part again whenever accounts
//! come and go cannot be made safe: two pictures with different accounts would
//! show different parts of one name, and enough of them spell it. So a name gets
//! its label once and keeps it, also after the account was removed or the mode
//! was off. Any number of pictures then says what one says. Later accounts have
//! to differ from the labels that exist; nobody shows more because of them.
//!
//! Whatever the accounts are, at most a third of a name shows. Where that is not
//! enough to tell two apart, the labels stay alike and the account ID, which does
//! not come from the name, tells them apart.
use crate::config::Config;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};

const FILE: &str = "private-names.json";
/// Shown when no label can be saved: unsaved labels could change later.
pub const HIDDEN: &str = "***";
const MAX_SHOWN: usize = 4;

/// One name as it is compared: the part before `@`, then the domain.
struct Name {
    chars: Vec<char>,
    local: usize,
}
impl Name {
    fn of(name: &str) -> Self {
        let name = key(name);
        let local = name
            .rfind('@')
            .map_or(name.chars().count(), |at| name[..at].chars().count());
        Self {
            chars: name.chars().filter(|c| !c.is_control()).collect(),
            local,
        }
    }
    /// The hard gate: how many characters may ever show.
    fn budget(&self) -> usize {
        (self.local / 3).min(MAX_SHOWN)
    }
    /// The default part: the first character, the first two of longer names.
    fn base(&self) -> usize {
        match self.budget() {
            0 => 0,
            1 | 2 => 1,
            _ => 2,
        }
    }
    /// `shown` is ascending. Every hidden run is `***`, whatever its length.
    fn label(&self, shown: &[usize]) -> String {
        let part = |range: std::ops::Range<usize>| {
            let mut out = String::new();
            let mut hidden = false;
            for i in range {
                if shown.contains(&i) {
                    out.push(self.chars[i]);
                } else if !hidden {
                    out.push_str(HIDDEN);
                }
                hidden = !shown.contains(&i);
            }
            out
        };
        let mut label = part(0..self.local);
        if shown.last().is_some_and(|i| *i > self.local) {
            label.push('@');
            label.push_str(&part(self.local + 1..self.chars.len()));
        }
        label
    }
}

fn key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Could a reader take `label` for `name`?
fn fits(label: &str, name: &Name) -> bool {
    fn run(pattern: &[char], text: &[char]) -> bool {
        match pattern {
            [] => text.is_empty(),
            ['*', '*', '*', rest @ ..] => (1..=text.len()).any(|n| run(rest, &text[n..])),
            [c, rest @ ..] => text.first() == Some(c) && run(rest, &text[1..]),
        }
    }
    let label: Vec<char> = label.chars().collect();
    match label.iter().position(|c| *c == '@') {
        Some(at) => {
            name.local < name.chars.len()
                && run(&label[..at], &name.chars[..name.local])
                && run(&label[at + 1..], &name.chars[name.local + 1..])
        }
        None => run(&label, &name.chars[..name.local]),
    }
}

/// The labels that do equally well for `name`: the fewest shown characters with
/// which no other present name fits, within the budget. `used` are all labels
/// given out before. If no label can do it, only the default part shows: a label
/// that merely fits fewer names would tell a reader about the names it still fits.
fn choices(name: &str, others: &[&str], used: &[&str]) -> Vec<String> {
    let me = Name::of(name);
    let others: Vec<Name> = others
        .iter()
        .filter(|other| key(other) != key(name))
        .map(|other| Name::of(other))
        .collect();
    let base: Vec<usize> = (0..me.base()).collect();
    let free: Vec<usize> = (me.base()..me.chars.len())
        .filter(|i| *i != me.local && me.chars[*i].is_alphanumeric())
        .collect();
    for extra in 0..=me.budget() - me.base() {
        // A domain character helps only where the part before `@` does not.
        for domain in [false, true] {
            let mut labels = Vec::new();
            subsets(&free, extra, &mut |picked| {
                if picked.last().is_some_and(|i| *i > me.local) != domain {
                    return;
                }
                let mut shown = base.clone();
                shown.extend_from_slice(picked);
                let label = me.label(&shown);
                if !used.contains(&label.as_str())
                    && !others.iter().any(|other| fits(&label, other))
                {
                    labels.push(label);
                }
            });
            if !labels.is_empty() {
                return labels;
            }
        }
    }
    vec![me.label(&base)]
}

fn subsets(from: &[usize], size: usize, visit: &mut impl FnMut(&[usize])) {
    fn go(from: &[usize], size: usize, picked: &mut Vec<usize>, visit: &mut impl FnMut(&[usize])) {
        if size == 0 {
            return visit(picked);
        }
        for i in 0..from.len().saturating_sub(size - 1) {
            picked.push(from[i]);
            go(&from[i + 1..], size - 1, picked, visit);
            picked.pop();
        }
    }
    go(from, size, &mut Vec::new(), visit);
}

/// The labels given out so far. Names are kept only as salted hashes, because a
/// removed account's label has to stay reserved for it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    salt: String,
    labels: BTreeMap<String, String>,
}
impl Book {
    fn new() -> Self {
        let salt: [u8; 16] = rand::rng().random();
        Self {
            salt: salt.iter().map(|b| format!("{b:02x}")).collect(),
            labels: BTreeMap::new(),
        }
    }
    /// An unreadable file is an error: a new one would give out new labels.
    fn load(home: &Path) -> std::io::Result<Self> {
        match std::fs::read(home.join(FILE)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::new()),
            Err(e) => Err(e),
        }
    }
    fn slot(&self, name: &str) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{}\n{}", self.salt, key(name)))
        )
    }
    fn get(&self, name: &str) -> String {
        self.labels
            .get(&self.slot(name))
            .cloned()
            .unwrap_or_else(|| HIDDEN.into())
    }
}

/// The name an account goes by: its address, or its label where it has none.
/// An account with neither shows no name and needs no hiding.
pub fn name_of<'a>(email: &'a str, label: &'a str) -> Option<&'a str> {
    [email, label].into_iter().find(|s| !s.trim().is_empty())
}

/// Is the mode on in the saved settings? `None`: they cannot be read.
pub(crate) fn enabled(home: &Path) -> Option<bool> {
    let text = crate::settings_live::checked_read(home).ok()?;
    text.map_or(Some(false), |text| {
        Config::parse_text(&text)
            .ok()
            .map(|config| config.tray.private_names)
    })
}

/// Whether names are hidden now. Settings that cannot be read right now must
/// not uncover names, so the last known answer stays.
pub(crate) fn on(home: &Path) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static LAST: AtomicBool = AtomicBool::new(false);
    let on = enabled(home).unwrap_or_else(|| LAST.load(Ordering::Relaxed));
    LAST.store(on, Ordering::Relaxed);
    on
}

/// Labels for `names`, in the same order. New names get and keep one here; only
/// the running core calls this, so labels have one writer.
pub(crate) fn assign(home: &Path, names: &[&str]) -> Vec<String> {
    static ONE_WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE_WRITER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let saved = Book::load(home).and_then(|mut book| {
        let mut added = false;
        for name in names {
            let slot = book.slot(name);
            if book.labels.contains_key(&slot) {
                continue;
            }
            let used: Vec<&str> = book.labels.values().map(String::as_str).collect();
            let mut choices = choices(name, names, &used);
            let pick = rand::rng().random_range(0..choices.len());
            book.labels.insert(slot, choices.swap_remove(pick));
            added = true;
        }
        if added {
            let bytes = serde_json::to_vec_pretty(&book)?;
            crate::platform::atomic_write_binding(&home.join(FILE), &bytes)?;
        }
        Ok(book)
    });
    match saved {
        Ok(book) => names.iter().map(|name| book.get(name)).collect(),
        Err(error) => {
            tracing::warn!(
                code = "private_names_unavailable",
                kind = ?error.kind(),
                "Private account names cannot be kept; hiding names fully"
            );
            vec![HIDDEN.into(); names.len()]
        }
    }
}

/// Labels already given out, for a reader that must not choose any.
pub fn saved(home: &Path, names: &[&str]) -> Vec<String> {
    match Book::load(home) {
        Ok(book) => names.iter().map(|name| book.get(name)).collect(),
        Err(_) => vec![HIDDEN.into(); names.len()],
    }
}

#[cfg(test)]
#[path = "private_names_tests.rs"]
mod tests;
