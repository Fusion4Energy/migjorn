//! The bins of a tally card (`F1`, `F2`, `F4`, `F6`, `F7`, `F8`): which
//! cells or surfaces each one scores, as MCNP makes them.
//!
//! A bin is a cell or surface, a group `(1 2 3)` scored as one, the `T`
//! bin, or a chain of levels for repeated structures, `(8 < 7[0 0 0] < 3)`:
//! cell 8, in element `[0 0 0]` of lattice cell 7, in cell 3. Checked
//! against MCNP 6.2's output (which names every bin it makes):
//!
//! - In a chain, a level of several entries makes one bin per entry
//!   (`(8 9 < 3)` is two bins), and so does a lattice range (`7[0:1 0:1
//!   0:0]` is four), unless the level is in parentheses, which makes it one
//!   union (`((8 9) < 3)` and `(8 < (7[0:1 0:0 0:0]) < 3)` are one bin).
//! - Bins of a chain run with the first (innermost) level fastest, and a
//!   lattice range with its first index fastest.
//! - Outside a chain, parentheses group cells into one bin: `(1 2)`.
//! - A union of chains, `((8 < 3) (9 < 3))`, is a fatal error in MCNP, and
//!   a chain needs its parentheses (`8 < 3` alone is one too).
//! - A lattice cell given without an index, `(8 < 7 < 3)`, means all of
//!   its elements, in one bin.

use std::fmt;

use crate::diagnostic::ReadError;

/// A cell or surface in a tally bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BinRef {
    /// The cell or surface number.
    pub number: i64,
    /// A macrobody facet: `5.2` is facet 2 of surface 5.
    pub facet: Option<u8>,
    /// A lattice element, `7[1 0 0]`; `None` for a plain cell, or for a
    /// lattice cell given without an index (all of its elements).
    pub element: Option<[i64; 3]>,
}

impl fmt::Display for BinRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.number)?;
        if let Some(facet) = self.facet {
            write!(f, ".{facet}")?;
        }
        if let Some([i, j, k]) = self.element {
            write!(f, "[{i} {j} {k}]")?;
        }
        Ok(())
    }
}

/// One bin of a tally card, as MCNP makes it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TallyBin {
    /// The levels of the bin, from the one scored outwards; each is one
    /// cell or surface, or several scored as one. A plain cell is one level
    /// of one cell, a group `(1 2)` one level of two.
    Levels(Vec<Vec<BinRef>>),
    /// The `T` bin: the union of the others.
    Total,
}

impl TallyBin {
    /// The cell or surface scored, when the bin's first level is a single
    /// one: what MCTAL files give for the bin.
    pub fn first(&self) -> Option<BinRef> {
        match self {
            TallyBin::Levels(levels) => match levels.first().map(Vec::as_slice) {
                Some([one]) => Some(*one),
                _ => None,
            },
            TallyBin::Total => None,
        }
    }
}

/// The bin as MCNP's output file names it: `1`, `(1 2)`, `(8<7[0 0 0]<3)`,
/// `(8 9<3)` for a union at the first level of a chain; `T` for the T bin.
impl fmt::Display for TallyBin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let level = |l: &[BinRef]| {
            l.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        };
        match self {
            TallyBin::Total => f.write_str("T"),
            TallyBin::Levels(levels) => match levels.as_slice() {
                [one] if one.len() == 1 => write!(f, "{}", one[0]),
                [one] => write!(f, "({})", level(one)),
                many => {
                    let parts: Vec<String> = many.iter().map(|l| level(l)).collect();
                    write!(f, "({})", parts.join("<"))
                }
            },
        }
    }
}

/// A piece of the bins' text.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    Open,
    Close,
    Less,
    /// `[i j k]` after a number: three inclusive ranges.
    Element([(i64, i64); 3]),
    Number(i64, Option<u8>),
    Total,
}

fn lex(text: &str) -> Result<Vec<Tok>, String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            c if c.is_ascii_whitespace() => i += 1,
            b'(' => {
                out.push(Tok::Open);
                i += 1;
            }
            b')' => {
                out.push(Tok::Close);
                i += 1;
            }
            b'<' => {
                out.push(Tok::Less);
                i += 1;
            }
            b'T' | b't' if b.get(i + 1).is_none_or(|c| !c.is_ascii_alphanumeric()) => {
                out.push(Tok::Total);
                i += 1;
            }
            b'[' => {
                let end = text[i..].find(']').ok_or("a `[` without its `]`")? + i;
                let inner = text[i + 1..end].replace(':', " : ");
                let words: Vec<&str> = inner.split_whitespace().collect();
                let mut ranges = Vec::new();
                let mut k = 0;
                while k < words.len() {
                    let lo: i64 = words[k]
                        .parse()
                        .map_err(|_| format!("`{}` in a lattice index", words[k]))?;
                    let hi = if words.get(k + 1) == Some(&":") {
                        let hi = words
                            .get(k + 2)
                            .and_then(|w| w.parse().ok())
                            .ok_or("a lattice range without its end")?;
                        k += 3;
                        hi
                    } else {
                        k += 1;
                        lo
                    };
                    if hi < lo {
                        return Err(format!("the lattice range {lo}:{hi} runs backwards"));
                    }
                    ranges.push((lo, hi));
                }
                let ranges: [(i64, i64); 3] = ranges.try_into().map_err(|_| {
                    format!("`[{}]` is not three lattice indices", &text[i + 1..end])
                })?;
                out.push(Tok::Element(ranges));
                i = end + 1;
            }
            c if c.is_ascii_digit() || c == b'-' || c == b'+' => {
                let start = i;
                i += 1;
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                let word = &text[start..i];
                let (n, facet) = match word.split_once('.') {
                    Some((n, f)) => (
                        n,
                        Some(
                            f.parse::<u8>()
                                .map_err(|_| format!("`{word}` is not a cell or surface"))?,
                        ),
                    ),
                    None => (word, None),
                };
                let n: i64 = n
                    .parse()
                    .map_err(|_| format!("`{word}` is not a cell or surface"))?;
                out.push(Tok::Number(n, facet));
            }
            _ => {
                let word: String = text[i..]
                    .chars()
                    .take_while(|c| !c.is_whitespace())
                    .collect();
                return Err(format!("`{word}` is not a tally bin"));
            }
        }
    }
    Ok(out)
}

/// One entry of a level as written: a cell (maybe a lattice range), or
/// several in parentheses.
#[derive(Debug)]
enum Entry {
    One(BinRef, Option<[(i64, i64); 3]>),
    Union(Vec<Entry>),
}

impl Entry {
    /// The choices this entry gives a level: one per element of a range,
    /// or one union.
    fn choices(&self) -> Vec<Vec<BinRef>> {
        match self {
            Entry::One(r, None) => vec![vec![*r]],
            Entry::One(r, Some(ranges)) => elements(ranges)
                .into_iter()
                .map(|e| {
                    vec![BinRef {
                        element: Some(e),
                        ..*r
                    }]
                })
                .collect(),
            Entry::Union(entries) => vec![entries
                .iter()
                .flat_map(|e| e.choices().into_iter().flatten())
                .collect()],
        }
    }
}

/// The elements of three ranges, the first index fastest.
fn elements(ranges: &[(i64, i64); 3]) -> Vec<[i64; 3]> {
    let mut out = Vec::new();
    for k in ranges[2].0..=ranges[2].1 {
        for j in ranges[1].0..=ranges[1].1 {
            for i in ranges[0].0..=ranges[0].1 {
                out.push([i, j, k]);
            }
        }
    }
    out
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.at).copied()
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.peek();
        self.at += 1;
        t
    }

    /// One entry: a number with maybe a lattice index, or `( entries )`.
    fn entry(&mut self) -> Result<Entry, String> {
        match self.next() {
            Some(Tok::Number(n, facet)) => {
                let r = BinRef {
                    number: n,
                    facet,
                    element: None,
                };
                if let Some(Tok::Element(ranges)) = self.peek() {
                    self.at += 1;
                    Ok(Entry::One(r, Some(ranges)))
                } else {
                    Ok(Entry::One(r, None))
                }
            }
            Some(Tok::Open) => {
                let mut entries = Vec::new();
                while self.peek() != Some(Tok::Close) {
                    if self.peek().is_none() {
                        return Err("a `(` without its `)`".into());
                    }
                    if self.peek() == Some(Tok::Less) {
                        return Err(
                            "a chain inside a group (MCNP rejects a union of chains)".into()
                        );
                    }
                    entries.push(self.entry()?);
                }
                self.at += 1;
                if entries.is_empty() {
                    return Err("empty parentheses".into());
                }
                Ok(Entry::Union(entries))
            }
            Some(t) => Err(format!("unexpected {t:?}")),
            None => Err("the bins end too soon".into()),
        }
    }

    /// One bin as written, with what it expands to.
    fn bin(&mut self) -> Result<Vec<TallyBin>, String> {
        match self.peek() {
            Some(Tok::Total) => {
                self.at += 1;
                Ok(vec![TallyBin::Total])
            }
            Some(Tok::Number(..)) => {
                let entry = self.entry()?;
                if self.peek() == Some(Tok::Less) {
                    return Err("a chain needs parentheses: `(8 < 3)`".into());
                }
                Ok(entry
                    .choices()
                    .into_iter()
                    .map(|c| TallyBin::Levels(vec![c]))
                    .collect())
            }
            Some(Tok::Open) => {
                self.at += 1;
                let mut levels: Vec<Vec<Entry>> = vec![Vec::new()];
                loop {
                    match self.peek() {
                        Some(Tok::Close) => {
                            self.at += 1;
                            break;
                        }
                        Some(Tok::Less) => {
                            self.at += 1;
                            levels.push(Vec::new());
                        }
                        None => return Err("a `(` without its `)`".into()),
                        _ => {
                            let e = self.entry()?;
                            levels.last_mut().expect("one level at least").push(e);
                        }
                    }
                }
                if levels.iter().any(Vec::is_empty) {
                    return Err("an empty level".into());
                }
                if levels.len() == 1 {
                    // A group: one bin, the union of all.
                    let union: Vec<BinRef> = levels[0]
                        .iter()
                        .flat_map(|e| e.choices().into_iter().flatten())
                        .collect();
                    return Ok(vec![TallyBin::Levels(vec![union])]);
                }
                // A chain: the product of each level's choices, the first
                // level fastest.
                let choices: Vec<Vec<Vec<BinRef>>> = levels
                    .iter()
                    .map(|l| l.iter().flat_map(Entry::choices).collect())
                    .collect();
                let mut bins: Vec<Vec<Vec<BinRef>>> = vec![Vec::new()];
                for level in choices.iter().rev() {
                    let mut next = Vec::with_capacity(bins.len() * level.len());
                    for outer in &bins {
                        for c in level {
                            let mut b = vec![c.clone()];
                            b.extend(outer.iter().cloned());
                            next.push(b);
                        }
                    }
                    bins = next;
                }
                Ok(bins.into_iter().map(TallyBin::Levels).collect())
            }
            Some(t) => Err(format!("unexpected {t:?}")),
            None => Ok(Vec::new()),
        }
    }
}

/// The bins `text` (a tally card's values) makes, in MCNP's order.
pub(crate) fn bins(text: &str) -> Result<Vec<TallyBin>, String> {
    let mut p = Parser {
        toks: lex(text)?,
        at: 0,
    };
    let mut out = Vec::new();
    while p.peek().is_some() {
        out.extend(p.bin()?);
    }
    Ok(out)
}

/// [`bins`] for a card, its error a [`ReadError`] over `span`.
pub(crate) fn read_bins(
    text: &str,
    span: std::ops::Range<usize>,
) -> Result<Vec<TallyBin>, ReadError> {
    bins(text).map_err(|e| ReadError::new(e, span))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(text: &str) -> Vec<String> {
        bins(text)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// MCNP 6.2's names for the bins of `tests/fixtures/mctal/probe.mcnp`
    /// and `levels.mcnp` in aci_tallies (2x2 lattice in cell 3).
    #[test]
    fn as_mcnp_makes_them() {
        assert_eq!(labels("1 2 3 4"), ["1", "2", "3", "4"]);
        assert_eq!(labels("(1 2) (3 4) 1 T"), ["(1 2)", "(3 4)", "1", "T"]);
        assert_eq!(
            labels("8 9 (8 < 7[0:3 0:0 0:0] < 3)"),
            [
                "8",
                "9",
                "(8<7[0 0 0]<3)",
                "(8<7[1 0 0]<3)",
                "(8<7[2 0 0]<3)",
                "(8<7[3 0 0]<3)"
            ]
        );
        assert_eq!(
            labels("(8 < 7[0:1 0:0 0:0] < 3) (8 9 < 7[2 0 0] < 3)"),
            [
                "(8<7[0 0 0]<3)",
                "(8<7[1 0 0]<3)",
                "(8<7[2 0 0]<3)",
                "(9<7[2 0 0]<3)"
            ]
        );
        assert_eq!(
            labels("(8 9 < 3) (8 < 7[1 0 0] 7[3 0 0] < 3) (8 < 3) T"),
            [
                "(8<3)",
                "(9<3)",
                "(8<7[1 0 0]<3)",
                "(8<7[3 0 0]<3)",
                "(8<3)",
                "T"
            ]
        );
        assert_eq!(labels("((8 9) < 3)"), ["(8 9<3)"]);
        assert_eq!(
            labels("(8 < (7[0:1 0:0 0:0]) < 3)"),
            ["(8<7[0 0 0] 7[1 0 0]<3)"]
        );
        assert_eq!(
            labels("(8 9 < 7[0:1 0:1 0:0] < 3)"),
            [
                "(8<7[0 0 0]<3)",
                "(9<7[0 0 0]<3)",
                "(8<7[1 0 0]<3)",
                "(9<7[1 0 0]<3)",
                "(8<7[0 1 0]<3)",
                "(9<7[0 1 0]<3)",
                "(8<7[1 1 0]<3)",
                "(9<7[1 1 0]<3)"
            ]
        );
        assert_eq!(
            labels("(8 < 7[0 0 0] 7[1 1 0] < 3) (9 < 3)"),
            ["(8<7[0 0 0]<3)", "(8<7[1 1 0]<3)", "(9<3)"]
        );
        assert_eq!(labels("(8 < 7 < 3)"), ["(8<7<3)"]);
        assert_eq!(labels("(8 < 7[0:1 0:1 0:0] < (3))").len(), 4);
        assert_eq!(
            labels("(8 9 < 7[0 0 0] < 3) (8 < 7[1 0 0] < 3) T"),
            ["(8<7[0 0 0]<3)", "(9<7[0 0 0]<3)", "(8<7[1 0 0]<3)", "T"]
        );
        assert_eq!(labels("1 (2 4) T"), ["1", "(2 4)", "T"]);
        assert_eq!(labels("5.2 (1.1 1.3)"), ["5.2", "(1.1 1.3)"]);
    }

    /// Through the lexer: comments, continuations, case, `*F`.
    #[test]
    fn from_cards() {
        let model = crate::parse(
            "t\n1 0 -1 imp:n=1\n\n1 so 1\n\nf24:n (8 9 < 7[0:1 0:0 0:0] $ two cells\n     < 3) &\n  t\n\
             *F14:N (1 2) 3\nf5:n 0 0 0 1\nfm24 2\n",
        );
        let bins = |name: &str| model.data_card(name).unwrap().tally_bins();
        let f24: Vec<String> = bins("f24")
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            f24,
            [
                "(8<7[0 0 0]<3)",
                "(9<7[0 0 0]<3)",
                "(8<7[1 0 0]<3)",
                "(9<7[1 0 0]<3)",
                "T"
            ]
        );
        assert_eq!(bins("f14").unwrap().len(), 2);
        assert!(bins("f5").is_err());
        assert!(bins("fm24").is_err());
    }

    #[test]
    fn what_mcnp_rejects() {
        for bad in [
            "((8 < 3) (9 < 3))",
            "8 < 3",
            "(8 < 3",
            "(8 < < 3)",
            "7[0:1 0 0",
            "7[1 0]",
            "(8 < 7[1:0 0 0] < 3)",
            "x",
        ] {
            assert!(bins(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn first_cells_as_mctal_gives_them() {
        let firsts: Vec<i64> = bins("(8 9 < 3) (1 2) T 5 ((8 9) < 3)")
            .unwrap()
            .iter()
            .map(|b| b.first().map_or(0, |r| r.number))
            .collect();
        assert_eq!(firsts, [8, 9, 0, 0, 5, 0]);
    }
}
