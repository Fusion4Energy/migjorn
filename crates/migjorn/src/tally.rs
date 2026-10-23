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
//! - A lattice index is fatal in a bin's first level: `7[0 0 0]`,
//!   `(7[0:1 0:0 0:0])` and `(7[0 0 0] < 3)` are all rejected.
//! - A group must be the only entry of its level, and holds no parentheses:
//!   `(((8 9)) < 3)` is fatal, and MCNP 6.2 makes one bin of `((8 9) 9 <
//!   3)` or `((1 2) 3)` but not of the cells written (the first scores as
//!   `(8 < 3)`), so these are errors here too.
//! - A lattice cell given without an index, `(8 < 7 < 3)`, means all of
//!   its elements, in one bin.
//! - `T` anywhere makes one `T` bin, the last: `T 1 2` and `1 T 2 T` are
//!   `1 2 T`.
//! - Shortcuts are read like numbers within a level or group: `1 2I 4` is
//!   `1 2 3 4`, `1 2R` is `1 1 1` (`T 1R` is `T` again), `2 1.5M` is `2 3`
//!   (to the nearest whole number), `(8 1R < 3)` is two bins. An `I` that
//!   does not step by whole numbers is fatal, as are `J`, `ILOG`, and any
//!   shortcut after `)` or `]`, or an `I` or `M` after `T`.

use std::fmt;
use std::ops::Range;

use migjorn_syntax::{Card, SyntaxKind};

use crate::diagnostic::ReadError;
use crate::scan::{byte_span, kind_at, parse_int, sig};
use crate::values::Shortcut;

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

/// Cells and surfaces one card's bins may make, every level of every bin
/// counted. A real card makes thousands; a typo in a lattice range
/// (`7[0:100000 0:1000 0:0]`) or a repeat (`1 100000000R`) would otherwise
/// allocate until the process aborts, which no caller can recover from.
const MAX_REFS: usize = 1 << 22;

/// What is wrong, and the token indices it is about.
type Fail = (String, Range<usize>);

/// A piece of the bins, and the tokens it was read from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Piece {
    pub(crate) tok: Tok,
    pub(crate) at: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Open,
    Close,
    Less,
    /// `[i j k]` after a number: three inclusive ranges.
    Element([(i64, i64); 3]),
    /// A cell or surface, maybe with a macrobody facet (`5.2`).
    Number(i64, Option<u8>),
    Total,
    /// `2R`, `3I`, `2M`, ...: read by [`expand`].
    Shortcut(Shortcut),
    /// A word that is no part of a bin, and why.
    Bad(String),
}

/// The pieces of the bins in tokens `range` of `card`, in order. Never
/// fails: what it cannot read is a [`Tok::Bad`], so the references in the
/// rest are still found.
pub(crate) fn pieces(card: &Card, range: Range<usize>) -> Vec<Piece> {
    let mut out = Vec::new();
    // An open `[`: its first token, and its text so far.
    let mut index: Option<(usize, String)> = None;
    let mut i = range.start;
    while let Some(k) = sig(card, i).filter(|&k| k < range.end) {
        i = k + 1;
        let mut text = card.token_text(k);
        if index.is_none() {
            let tok = match kind_at(card, k) {
                Some(SyntaxKind::LParen) => Some(Tok::Open),
                Some(SyntaxKind::RParen) => Some(Tok::Close),
                Some(SyntaxKind::Lt) => Some(Tok::Less),
                _ => None,
            };
            if let Some(tok) = tok {
                out.push(Piece { tok, at: k..k + 1 });
                continue;
            }
            // `7[0` opens an index; the cell before it is a token of its own.
            let Some((head, rest)) = text.split_once('[') else {
                out.push(Piece {
                    tok: word(text),
                    at: k..k + 1,
                });
                continue;
            };
            if !head.is_empty() {
                out.push(Piece {
                    tok: word(head),
                    at: k..k + 1,
                });
            }
            index = Some((k, String::new()));
            text = rest;
        }
        let (start, inner) = index.as_mut().expect("inside a `[`");
        inner.push(' ');
        match text.split_once(']') {
            None => inner.push_str(text),
            Some((last, rest)) => {
                inner.push_str(last);
                out.push(Piece {
                    tok: element(inner),
                    at: *start..k + 1,
                });
                if !rest.is_empty() {
                    out.push(Piece {
                        tok: Tok::Bad(format!("`{rest}` after a lattice index")),
                        at: k..k + 1,
                    });
                }
                index = None;
            }
        }
    }
    if let Some((start, _)) = index {
        out.push(Piece {
            tok: Tok::Bad("a `[` without its `]`".into()),
            at: start..range.end,
        });
    }
    out
}

/// One word outside a lattice index.
fn word(text: &str) -> Tok {
    if text.eq_ignore_ascii_case("t") {
        return Tok::Total;
    }
    if let Some(n) = parse_int(text) {
        return Tok::Number(n, None);
    }
    if let Some((n, facet)) = text.split_once('.') {
        if let (Some(n), Ok(facet)) = (parse_int(n), facet.parse::<u8>()) {
            return Tok::Number(n, Some(facet));
        }
    }
    match Shortcut::parse(text) {
        Some(s) => Tok::Shortcut(s),
        None => Tok::Bad(format!("`{text}` is not a tally bin")),
    }
}

/// The inside of `[...]`: three indices or inclusive ranges `lo:hi`.
fn element(inner: &str) -> Tok {
    let spaced = inner.replace(':', " : ");
    let words: Vec<&str> = spaced.split_whitespace().collect();
    let mut ranges = Vec::new();
    let mut k = 0;
    while k < words.len() {
        let Some(lo) = parse_int(words[k]) else {
            return Tok::Bad(format!("`{}` in a lattice index", words[k]));
        };
        let hi = if words.get(k + 1) == Some(&":") {
            let Some(hi) = words.get(k + 2).and_then(|w| parse_int(w)) else {
                return Tok::Bad("a lattice range without its end".into());
            };
            k += 3;
            hi
        } else {
            k += 1;
            lo
        };
        if hi < lo {
            return Tok::Bad(format!("the lattice range {lo}:{hi} runs backwards"));
        }
        ranges.push((lo, hi));
    }
    match ranges.try_into() {
        Ok(ranges) => Tok::Element(ranges),
        Err(_) => Tok::Bad(format!("`[{}]` is not three lattice indices", inner.trim())),
    }
}

/// Spend `n` of what the bins may still make.
fn take(budget: &mut usize, n: usize, at: &Range<usize>) -> Result<(), Fail> {
    if n > *budget {
        return Err((
            format!("the bins make more than {MAX_REFS} cells or surfaces"),
            at.clone(),
        ));
    }
    *budget -= n;
    Ok(())
}

/// `pieces` with the shortcuts written out, as MCNP reads them in bins (see
/// the module docs): each one acts on the piece just before it.
fn expand(card: &Card, pieces: Vec<Piece>, budget: &mut usize) -> Result<Vec<Piece>, Fail> {
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    for (n, p) in pieces.iter().enumerate() {
        let Tok::Shortcut(s) = p.tok else {
            out.push(p.clone());
            continue;
        };
        let text = card.token_text(p.at.start);
        let fail = |what: &str| Err((format!("`{text}` {what}"), p.at.clone()));
        let prev = out.last().map(|q| &q.tok);
        let made: Vec<Tok> =
            match s {
                Shortcut::Jump(_) | Shortcut::Interpolate { log: true, .. } => {
                    return fail("is not taken among tally bins");
                }
                Shortcut::Repeat(r) => {
                    match prev {
                        Some(t @ (Tok::Number(..) | Tok::Total)) => {
                            take(budget, r, &p.at)?;
                            vec![t.clone(); r]
                        }
                        _ => return fail(
                            "repeats the cell, surface or `T` just before it, and there is none",
                        ),
                    }
                }
                Shortcut::Interpolate { n: count, .. } => {
                    let next = pieces.get(n + 1).map(|q| &q.tok);
                    let (Some(&Tok::Number(a, None)), Some(&Tok::Number(b, None))) = (prev, next)
                    else {
                        return fail("interpolates between two cell or surface numbers");
                    };
                    take(budget, count, &p.at)?;
                    let steps = count as i128 + 1;
                    let span = i128::from(b) - i128::from(a);
                    if span % steps != 0 {
                        return fail(&format!("does not step from {a} to {b} by whole numbers"));
                    }
                    let step = span / steps;
                    (1..=count as i128)
                        .map(|j| Tok::Number((i128::from(a) + step * j) as i64, None))
                        .collect()
                }
                Shortcut::Multiply(x) => match prev {
                    Some(&Tok::Number(a, None)) => {
                        let v = (a as f64 * x).round();
                        if v.is_nan() || v.abs() >= 9.0e15 {
                            return fail("makes a number out of range");
                        }
                        vec![Tok::Number(v as i64, None)]
                    }
                    _ => return fail(
                        "multiplies the cell or surface number just before it, and there is none",
                    ),
                },
            };
        out.extend(made.into_iter().map(|tok| Piece {
            tok,
            at: p.at.clone(),
        }));
    }
    Ok(out)
}

/// One entry of a level as written: a cell (maybe a lattice range), or
/// several in parentheses (which hold no parentheses themselves).
#[derive(Debug)]
enum Entry {
    One {
        r: BinRef,
        ranges: Option<[(i64, i64); 3]>,
        at: Range<usize>,
    },
    Union {
        entries: Vec<Entry>,
        at: Range<usize>,
    },
}

impl Entry {
    /// The choices this entry gives a level: one per element of a range,
    /// or one union.
    fn choices(&self, budget: &mut usize) -> Result<Vec<Vec<BinRef>>, Fail> {
        Ok(match self {
            Entry::One {
                r, ranges: None, ..
            } => vec![vec![*r]],
            Entry::One {
                r,
                ranges: Some(ranges),
                at,
            } => {
                let count = ranges
                    .iter()
                    .map(|&(lo, hi)| (i128::from(hi) - i128::from(lo) + 1) as u128)
                    .try_fold(1u128, u128::checked_mul)
                    .unwrap_or(u128::MAX);
                take(budget, usize::try_from(count).unwrap_or(usize::MAX), at)?;
                elements(ranges)
                    .into_iter()
                    .map(|e| {
                        vec![BinRef {
                            element: Some(e),
                            ..*r
                        }]
                    })
                    .collect()
            }
            Entry::Union { entries, .. } => {
                let mut union = Vec::new();
                for e in entries {
                    union.extend(e.choices(budget)?.into_iter().flatten());
                }
                vec![union]
            }
        })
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

fn describe(tok: &Tok) -> String {
    match tok {
        Tok::Open => "`(`".into(),
        Tok::Close => "`)`".into(),
        Tok::Less => "`<`".into(),
        Tok::Element(_) => "a lattice index without its cell".into(),
        Tok::Total => "`T`".into(),
        Tok::Number(..) | Tok::Shortcut(_) | Tok::Bad(_) => "a word".into(),
    }
}

struct Parser {
    pieces: Vec<Piece>,
    at: usize,
    /// The token index past the bins: where an error at the end points.
    end: usize,
    budget: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.pieces.get(self.at).map(|p| &p.tok)
    }

    /// The tokens of the next piece, or the end of the bins.
    fn here(&self) -> Range<usize> {
        self.pieces
            .get(self.at)
            .map_or(self.end..self.end, |p| p.at.clone())
    }

    /// One entry: a number with maybe a lattice index, or `( entries )`.
    /// `first`: the entry is in a bin's first level, which takes no index.
    fn entry(&mut self, first: bool) -> Result<Entry, Fail> {
        let at = self.here();
        let tok = self.peek().cloned();
        self.at += 1;
        match tok {
            Some(Tok::Number(n, facet)) => {
                let r = BinRef {
                    number: n,
                    facet,
                    element: None,
                };
                let Some(&Tok::Element(ranges)) = self.peek() else {
                    return Ok(Entry::One {
                        r,
                        ranges: None,
                        at,
                    });
                };
                let index = self.here();
                if first {
                    return Err((
                        "a lattice index in a bin's first level (MCNP rejects it)".into(),
                        index,
                    ));
                }
                self.at += 1;
                Ok(Entry::One {
                    r,
                    ranges: Some(ranges),
                    at: at.start..index.end,
                })
            }
            Some(Tok::Open) => {
                let mut entries = Vec::new();
                loop {
                    match self.peek() {
                        Some(Tok::Close) => break,
                        None => return Err(("a `(` without its `)`".into(), at)),
                        Some(Tok::Less) => {
                            return Err((
                                "a chain inside a group (MCNP rejects a union of chains)".into(),
                                self.here(),
                            ))
                        }
                        Some(Tok::Open) => {
                            return Err((
                                "parentheses inside a group (MCNP rejects them)".into(),
                                self.here(),
                            ))
                        }
                        Some(_) => entries.push(self.entry(first)?),
                    }
                }
                let close = self.here();
                self.at += 1;
                if entries.is_empty() {
                    return Err(("empty parentheses".into(), at.start..close.end));
                }
                Ok(Entry::Union {
                    entries,
                    at: at.start..close.end,
                })
            }
            Some(Tok::Bad(why)) => Err((why, at)),
            Some(t) => Err((format!("unexpected {}", describe(&t)), at)),
            None => Err(("the bins end too soon".into(), at)),
        }
    }

    /// One bin as written, with what it expands to.
    fn bin(&mut self) -> Result<Vec<TallyBin>, Fail> {
        let open = self.here();
        if self.peek() != Some(&Tok::Open) {
            let entry = self.entry(true)?;
            if self.peek() == Some(&Tok::Less) {
                return Err(("a chain needs parentheses: `(8 < 3)`".into(), self.here()));
            }
            return Ok(entry
                .choices(&mut self.budget)?
                .into_iter()
                .map(|c| TallyBin::Levels(vec![c]))
                .collect());
        }
        self.at += 1;
        let mut levels: Vec<Vec<Entry>> = vec![Vec::new()];
        let close = loop {
            match self.peek() {
                Some(Tok::Close) => {
                    let close = self.here();
                    self.at += 1;
                    break close;
                }
                Some(Tok::Less) => {
                    self.at += 1;
                    levels.push(Vec::new());
                }
                None => return Err(("a `(` without its `)`".into(), open)),
                _ => {
                    let first = levels.len() == 1;
                    let e = self.entry(first)?;
                    levels.last_mut().expect("one level at least").push(e);
                }
            }
        };
        let at = open.start..close.end;
        if levels.iter().any(Vec::is_empty) {
            return Err(("an empty level".into(), at));
        }
        // MCNP 6.2 makes one bin of such a level, but not of the cells
        // written: `((8 9) 9 < 3)` scores as `(8 < 3)`.
        for level in levels.iter().filter(|l| l.len() > 1) {
            if let Some(Entry::Union { at, .. }) =
                level.iter().find(|e| matches!(e, Entry::Union { .. }))
            {
                return Err((
                    "a group beside other entries of its level (MCNP 6.2 does not score it as written)"
                        .into(),
                    at.clone(),
                ));
            }
        }
        let mut choices: Vec<Vec<Vec<BinRef>>> = Vec::with_capacity(levels.len());
        for level in &levels {
            let mut c = Vec::new();
            for e in level {
                c.extend(e.choices(&mut self.budget)?);
            }
            choices.push(c);
        }
        if choices.len() == 1 {
            // A group: one bin, the union of all.
            let union = choices.pop().expect("one level").concat();
            return Ok(vec![TallyBin::Levels(vec![union])]);
        }
        // A chain: the product of each level's choices, the first level
        // fastest. Count what it makes before making it.
        let count = choices
            .iter()
            .try_fold(1u128, |n, c| n.checked_mul(c.len() as u128));
        let refs = count.and_then(|count| {
            choices.iter().try_fold(0u128, |sum, c| {
                let size: u128 = c.iter().map(|x| x.len() as u128).sum();
                sum.checked_add(size.checked_mul(count / c.len() as u128)?)
            })
        });
        let refs = refs
            .and_then(|r| usize::try_from(r).ok())
            .unwrap_or(usize::MAX);
        take(&mut self.budget, refs, &at)?;
        let mut bins: Vec<Vec<Vec<BinRef>>> = vec![Vec::new()];
        for level in choices.iter().rev() {
            let mut next = Vec::with_capacity(bins.len() * level.len());
            for outer in &bins {
                for c in level {
                    let mut b = Vec::with_capacity(outer.len() + 1);
                    b.push(c.clone());
                    b.extend(outer.iter().cloned());
                    next.push(b);
                }
            }
            bins = next;
        }
        Ok(bins.into_iter().map(TallyBin::Levels).collect())
    }
}

/// The bins tokens `range` of `card` (a tally card's values) make, in
/// MCNP's order.
fn bins(card: &Card, range: Range<usize>) -> Result<Vec<TallyBin>, Fail> {
    let mut budget = MAX_REFS;
    let pieces = expand(card, pieces(card, range.clone()), &mut budget)?;
    let mut p = Parser {
        pieces,
        at: 0,
        end: range.end,
        budget,
    };
    let mut out = Vec::new();
    let mut total = false;
    while let Some(tok) = p.peek() {
        if *tok == Tok::Total {
            total = true;
            p.at += 1;
        } else {
            out.extend(p.bin()?);
        }
    }
    if total {
        out.push(TallyBin::Total);
    }
    Ok(out)
}

/// [`bins`], its error a [`ReadError`] over the tokens at fault.
pub(crate) fn read_bins(card: &Card, range: Range<usize>) -> Result<Vec<TallyBin>, ReadError> {
    bins(card, range).map_err(|(message, at)| ReadError::new(message, byte_span(card, at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "t\n1 0 -1 imp:n=1\n\n1 so 1\n\nf4:n ";

    fn bins(text: &str) -> Result<Vec<TallyBin>, ReadError> {
        crate::parse(&format!("{HEAD}{text}\n"))
            .data_card("f4")
            .unwrap()
            .tally_bins()
    }

    fn labels(text: &str) -> Vec<String> {
        bins(text)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// The text an error points at in `f4:n {text}`.
    fn fault(text: &str) -> String {
        let card = format!("f4:n {text}\n");
        let span = bins(text).unwrap_err().span;
        card[span].to_string()
    }

    /// MCNP 6.2's names for the bins of `tests/fixtures/mctal/probe.mcnp`
    /// and `levels.mcnp` in aci_mesh (2x2 lattice in cell 3).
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
        assert_eq!(labels("(8 < 7 [0 0 0] < 3)"), ["(8<7[0 0 0]<3)"]);
    }

    /// MCNP 6.2 on `levels.mcnp` with each card in turn.
    #[test]
    fn shortcuts_and_t_as_mcnp_reads_them() {
        assert_eq!(labels("1 2i 4"), ["1", "2", "3", "4"]);
        assert_eq!(labels("1 2r"), ["1", "1", "1"]);
        assert_eq!(labels("1 2m"), ["1", "2"]);
        assert_eq!(labels("2 1.5m"), ["2", "3"]);
        assert_eq!(labels("1 1.5m"), ["1", "2"]);
        assert_eq!(labels("(1 2i 4) T"), ["(1 2 3 4)", "T"]);
        assert_eq!(labels("(1 1r)"), ["(1 1)"]);
        assert_eq!(labels("(8 1r < 3)"), ["(8<3)", "(8<3)"]);
        assert_eq!(labels("(8 < 7 1r < 3)"), ["(8<7<3)", "(8<7<3)"]);
        assert_eq!(labels("((8 1r) < 3)"), ["(8 8<3)"]);
        assert_eq!(labels("T 1 2"), ["1", "2", "T"]);
        assert_eq!(labels("1 T 2"), ["1", "2", "T"]);
        assert_eq!(labels("1 T 2 T"), ["1", "2", "T"]);
        assert_eq!(labels("1 T 1r"), ["1", "T"]);
        assert_eq!(labels("1 2 T 1r"), ["1", "2", "T"]);
        assert_eq!(labels("1 1r T"), ["1", "1", "T"]);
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

    /// Each is a fatal error in MCNP 6.2.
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
            "7[0 0 0]",
            "7[0:1 0:0 0:0]",
            "(7[0:1 0:0 0:0])",
            "(7[0 0 0] < 3)",
            "1 j 4",
            "1 2ilog 4",
            "1 1i 4",
            "(1 2) 1r",
            "(8 < 7[0 0 0] < 3) 1r",
            "(8 < 7[0 0 0] 2r < 3)",
            "1 T 1i 4",
            "1 T 2m",
            "(8 < 7 < 3) 1i 4",
            "(((8 9)) < 3)",
            "(8 < ((7[0 0 0])) < 3)",
            "((8 9)) < 3)",
        ] {
            assert!(bins(bad).is_err(), "{bad}");
        }
    }

    /// MCNP 6.2 accepts these, but does not score what they say.
    #[test]
    fn groups_beside_other_entries() {
        for odd in [
            "((8 9) 9 < 3)",
            "(9 (8 9) < 3)",
            "(8 (9) 8 < 3)",
            "(8 < (7[0 0 0]) 7[1 0 0] < 3)",
            "(8 < 7[0 0 0] < (3) (4))",
            "((1 2) 3)",
            "(1 (2 3))",
        ] {
            assert!(bins(odd).is_err(), "{odd}");
        }
        assert_eq!(fault("(8 9 (8) < 3)"), "(8)");
        assert_eq!(labels("((1 2))"), ["(1 2)"]);
        assert_eq!(labels("(1 2) (3)"), ["(1 2)", "3"]);
    }

    #[test]
    fn errors_point_at_the_fault() {
        assert_eq!(fault("1 2 x 4"), "x");
        assert_eq!(fault("1 (2 3) 1r"), "1r");
        assert_eq!(fault("1 7[0 0 0]"), "7[0 0 0]");
        assert_eq!(fault("(8 < 7[0:1 0 0 < 3)"), "7[0:1 0 0 < 3)");
        assert_eq!(fault("1 (2 3"), "(");
        assert_eq!(fault("1 2 8 < 3"), "<");
    }

    /// A typo must not allocate the machine away.
    #[test]
    fn huge_expansions_are_errors() {
        for huge in [
            "(8 < 7[0:100000 0:1000 0:0] < 3)",
            "(8 < 7[-9000000000000000000:9000000000000000000 0 0] < 3)",
            "(8 < (7[0:100000 0:1000 0:0]) < 3)",
            "1 100000000000r",
            "1 100000000000i 100000000001",
            "(1 2000r < 2 2000r < 3 2000r)",
        ] {
            let e = bins(huge).unwrap_err();
            assert!(e.message.contains("more than"), "{huge}: {}", e.message);
        }
        assert_eq!(bins("(8 < 7[0:99 0:99 0:9] < 3)").unwrap().len(), 100_000);
    }

    #[test]
    fn first_cells_as_mctal_gives_them() {
        let firsts: Vec<i64> = bins("(8 9 < 3) (1 2) T 5 ((8 9) < 3)")
            .unwrap()
            .iter()
            .map(|b| b.first().map_or(0, |r| r.number))
            .collect();
        assert_eq!(firsts, [8, 9, 0, 5, 0, 0]);
    }
}
