//! Value lists of data cards: shortcut expansion and `keyword [=] values`
//! splitting.
//!
//! The shortcuts are read the way MCNP 6.2 and 6.3 read them, checked by
//! running MCNP on each case (`docs/03-mcnp-reference.md`, "Value lists"):
//!
//! - `nR` / `R` repeats the previous value n (1) times.
//! - `nI` / `I` inserts n (1) linear interpolates before the next value.
//! - `nILOG` / `nLOG` inserts n log interpolates; a bare `ILOG` is 0 of them
//!   and a bare `LOG` is not a shortcut. Both ends must be nonzero and of the
//!   same sign.
//! - `xM` is the previous value times x (any real x).
//! - `nJ` / `J` leaves n (1) values at their default.
//!
//! A shortcut cannot start a list, follow a `J`, or follow an interpolation
//! shortcut; a count is digits only (`2.5R` is not a shortcut).
//!
//! One quirk is reproduced because MCNP's result differs from what the list
//! reads as: MCNP carries an integer copy of the previous value, which `xM`
//! updates only for a whole x. A linear `nI` starts from that integer copy when
//! the gap to the next value divides evenly by n + 1, and from the real value
//! otherwise. The two agree except after a fractional `xM`: `4 1.5M 1I 30`
//! reads as `4 6 17 30`, not `4 6 18 30`.

use migjorn_syntax::{Card, SyntaxKind};
use std::ops::Range;

use crate::diagnostic::ReadError;
use crate::scan::{byte_span, kind_at, parse_float, sig};

/// A list of values on a card: the token range and its significant words.
/// Cheap to copy; reads on demand.
#[derive(Debug, Clone, Copy)]
pub struct Values<'a> {
    card: &'a Card,
    start: usize,
    end: usize,
}

impl<'a> Values<'a> {
    /// The values in token range `start..end` of `card`.
    pub(crate) fn new(card: &'a Card, start: usize, end: usize) -> Values<'a> {
        let end = end.min(card.tokens().len());
        Values {
            card,
            start: start.min(end),
            end,
        }
    }

    /// Token index range in the card, trivia included: what an edit splices.
    pub fn tokens(&self) -> Range<usize> {
        self.start..self.end
    }

    /// Token indices of the words, trivia skipped.
    pub fn word_tokens(&self) -> impl Iterator<Item = usize> + 'a {
        let card = self.card;
        let end = self.end;
        (self.start..end).filter(move |&i| !card.tokens()[i].is_trivia())
    }

    /// The words as written, comments and continuations skipped.
    pub fn words(&self) -> impl Iterator<Item = &'a str> + 'a {
        let card = self.card;
        self.word_tokens().map(move |i| card.token_text(i))
    }

    /// Number of words as written (shortcuts not expanded).
    pub fn len(&self) -> usize {
        self.word_tokens().count()
    }

    pub fn is_empty(&self) -> bool {
        self.word_tokens().next().is_none()
    }

    /// The exact source text spanning the values, trimmed.
    pub fn text(&self) -> &'a str {
        let span = byte_span(self.card, self.start..self.end);
        self.card.text()[span].trim()
    }

    /// Byte range of the values in the card's text.
    pub fn span(&self) -> Range<usize> {
        byte_span(self.card, self.start..self.end)
    }

    /// The values as numbers, shortcuts expanded. A `J` is an error: use
    /// [`Values::expand`] where a default makes sense.
    pub fn numbers(&self) -> Result<Vec<f64>, ReadError> {
        let toks: Vec<usize> = self.word_tokens().collect();
        let expanded = expand(self.card, &toks)?;
        expanded
            .into_iter()
            .zip(jump_tokens(self.card, &toks))
            .map(|(v, tok)| {
                v.ok_or_else(|| {
                    ReadError::new(
                        format!(
                            "`{}` leaves a value at its default here",
                            self.card.token_text(tok)
                        ),
                        byte_span(self.card, tok..tok + 1),
                    )
                })
            })
            .collect()
    }

    /// The values with shortcuts expanded; `None` for each value a `J` jumps.
    pub fn expand(&self) -> Result<Vec<Option<f64>>, ReadError> {
        let toks: Vec<usize> = self.word_tokens().collect();
        expand(self.card, &toks)
    }
}

/// The token each expanded value came from, for error spans: one entry per
/// expanded value. Only consulted when a `J` turns up, so its cost is off the
/// common path.
fn jump_tokens<'a>(card: &'a Card, toks: &'a [usize]) -> impl Iterator<Item = usize> + 'a {
    toks.iter().flat_map(move |&k| {
        let n = match Shortcut::parse(card.token_text(k)) {
            Some(Shortcut::Jump(n)) | Some(Shortcut::Repeat(n)) => n,
            Some(Shortcut::Interpolate { n, .. }) => n,
            Some(Shortcut::Multiply(_)) => 1,
            None => 1,
        };
        std::iter::repeat_n(k, n)
    })
}

/// One `keyword [=] values` entry of a data card.
#[derive(Debug, Clone, Copy)]
pub struct KeywordEntry<'a> {
    /// Index of the keyword in the list given to `keyword_entries`.
    pub keyword: usize,
    /// The keyword as written.
    pub name: &'a str,
    /// Token index of the keyword.
    pub token: usize,
    /// The values after it, `=` excluded.
    pub values: Values<'a>,
}

/// Split the tokens of `card` from `from` on into `keyword [=] values`
/// entries. An identifier in `keywords` (case ignored) starts an entry unless
/// it sits inside parentheses; any other word is a value, so a keyword whose
/// values are words (`GEOM=CYL`) needs nothing special.
///
/// Errors: a word before the first keyword, and a keyword given twice.
pub(crate) fn keyword_entries<'a>(
    card: &'a Card,
    from: usize,
    keywords: &[&str],
) -> Result<Vec<KeywordEntry<'a>>, ReadError> {
    let end = card.tokens().len();
    let mut out: Vec<KeywordEntry<'a>> = Vec::new();
    let mut depth = 0i32;
    // Token after the last value of the open entry.
    let mut close_at = from;
    let mut i = from;
    while let Some(k) = sig(card, i) {
        i = k + 1;
        let kind = kind_at(card, k);
        let keyword = (depth == 0 && kind == Some(SyntaxKind::Ident))
            .then(|| {
                let text = card.token_text(k);
                keywords.iter().position(|w| w.eq_ignore_ascii_case(text))
            })
            .flatten();
        if let Some(index) = keyword {
            if let Some(open) = out.last_mut() {
                open.values = Values::new(card, open.values.start, close_at);
            }
            if let Some(first) = out.iter().find(|e| e.keyword == index) {
                return Err(ReadError::new(
                    format!("`{}` is given twice", first.name.to_ascii_uppercase()),
                    byte_span(card, k..k + 1),
                ));
            }
            // An `=` right after the keyword is optional and not a value.
            let mut start = k + 1;
            if let Some(eq) = sig(card, k + 1).filter(|&j| kind_at(card, j) == Some(SyntaxKind::Eq))
            {
                start = eq + 1;
                i = eq + 1;
            }
            close_at = start;
            out.push(KeywordEntry {
                keyword: index,
                name: card.token_text(k),
                token: k,
                values: Values::new(card, start, start),
            });
            continue;
        }
        match kind {
            Some(SyntaxKind::LParen) => depth += 1,
            Some(SyntaxKind::RParen) => depth -= 1,
            _ => {}
        }
        if out.is_empty() {
            return Err(ReadError::new(
                format!("`{}` comes before any keyword", card.token_text(k)),
                byte_span(card, k..k + 1),
            ));
        }
        close_at = k + 1;
    }
    if let Some(open) = out.last_mut() {
        open.values = Values::new(card, open.values.start, close_at.min(end));
    }
    Ok(out)
}

/// A shortcut word, by its letters and count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Shortcut {
    Repeat(usize),
    Interpolate { n: usize, log: bool },
    Multiply(f64),
    Jump(usize),
}

impl Shortcut {
    /// Read a shortcut word (`2R`, `I`, `3ILOG`, `1.5M`, `J`). `None` for
    /// anything else, numbers included.
    pub(crate) fn parse(text: &str) -> Option<Shortcut> {
        let suffix = |s: &str| {
            text.len() >= s.len()
                && text.is_char_boundary(text.len() - s.len())
                && text[text.len() - s.len()..].eq_ignore_ascii_case(s)
        };
        let count_of = |s: &str| &text[..text.len() - s.len()];
        let n = |count: &str| -> Option<usize> {
            if count.is_empty() {
                Some(1)
            } else if count.bytes().all(|b| b.is_ascii_digit()) {
                count.parse().ok()
            } else {
                None
            }
        };
        if suffix("ilog") {
            // A bare `ILOG` is zero interpolates, unlike a bare `I`.
            let count = count_of("ilog");
            let n = if count.is_empty() { Some(0) } else { n(count) };
            n.map(|n| Shortcut::Interpolate { n, log: true })
        } else if suffix("log") {
            let count = count_of("log");
            (!count.is_empty())
                .then(|| n(count))
                .flatten()
                .map(|n| Shortcut::Interpolate { n, log: true })
        } else if suffix("r") {
            n(count_of("r")).map(Shortcut::Repeat)
        } else if suffix("i") {
            n(count_of("i")).map(|n| Shortcut::Interpolate { n, log: false })
        } else if suffix("j") {
            n(count_of("j")).map(Shortcut::Jump)
        } else if suffix("m") {
            let count = count_of("m");
            (!count.is_empty())
                .then(|| parse_float(count))
                .flatten()
                .map(Shortcut::Multiply)
        } else {
            None
        }
    }
}

/// Largest expanded list read. Far past any real card; it keeps a stray
/// `100000000R` from allocating gigabytes.
const MAX_EXPANDED: usize = 1 << 26;

fn whole(v: f64) -> Option<i64> {
    (v.fract() == 0.0 && v.abs() < 9.0e15).then_some(v as i64)
}

/// Expand the words at token indices `toks`: numbers and shortcuts.
pub(crate) fn expand(card: &Card, toks: &[usize]) -> Result<Vec<Option<f64>>, ReadError> {
    let err = |k: usize, message: String| Err(ReadError::new(message, byte_span(card, k..k + 1)));
    let mut out: Vec<Option<f64>> = Vec::with_capacity(toks.len());
    // The previous value, and MCNP's integer copy of it.
    let mut real: Option<f64> = None;
    let mut int: Option<i64> = None;
    // An interpolation waiting for its end value: (token, count, log).
    let mut pending: Option<(usize, usize, bool)> = None;
    // Whether the previous word was a `J`.
    let mut after_jump = false;

    for &k in toks {
        let text = card.token_text(k);
        let number = (kind_at(card, k) == Some(SyntaxKind::Number))
            .then(|| parse_float(text))
            .flatten();
        if let Some(b) = number {
            if let Some((tok, n, log)) = pending.take() {
                let a = real.expect("an interpolation follows a value");
                let steps = (n + 1) as f64;
                if log {
                    if a == 0.0 || b == 0.0 || (a < 0.0) != (b < 0.0) {
                        return err(
                            tok,
                            format!(
                                "`{}` needs nonzero ends of the same sign, not {a} and {b}",
                                card.token_text(tok)
                            ),
                        );
                    }
                    let ratio = b / a;
                    out.extend((1..=n).map(|i| Some(a * ratio.powf(i as f64 / steps))));
                } else {
                    let from = match (int, whole(b)) {
                        (Some(m), Some(e)) if (e - m) % (n as i64 + 1) == 0 => m as f64,
                        _ => a,
                    };
                    out.extend((1..=n).map(|i| Some(from + (b - from) * (i as f64 / steps))));
                }
            }
            out.push(Some(b));
            real = Some(b);
            int = whole(b);
            after_jump = false;
            continue;
        }
        let Some(shortcut) = Shortcut::parse(text) else {
            return err(k, format!("`{text}` is not a number"));
        };
        if let Some((tok, ..)) = pending {
            return err(
                tok,
                format!("`{}` must be followed by a number", card.token_text(tok)),
            );
        }
        if let Shortcut::Jump(n) = shortcut {
            if out.len() + n > MAX_EXPANDED {
                return err(k, format!("`{text}` expands past {MAX_EXPANDED} values"));
            }
            out.extend(std::iter::repeat_n(None, n));
            real = None;
            int = None;
            after_jump = true;
            continue;
        }
        if after_jump {
            return err(k, format!("`{text}` cannot follow a `J`"));
        }
        let Some(last) = real else {
            return err(k, format!("`{text}` has no value before it"));
        };
        match shortcut {
            Shortcut::Repeat(n) => {
                if out.len() + n > MAX_EXPANDED {
                    return err(k, format!("`{text}` expands past {MAX_EXPANDED} values"));
                }
                out.extend(std::iter::repeat_n(Some(last), n));
            }
            Shortcut::Interpolate { n, log } => {
                if out.len() + n > MAX_EXPANDED {
                    return err(k, format!("`{text}` expands past {MAX_EXPANDED} values"));
                }
                pending = Some((k, n, log));
            }
            Shortcut::Multiply(x) => {
                let v = last * x;
                out.push(Some(v));
                real = Some(v);
                // MCNP updates its integer copy only for a whole multiplier.
                if let Some(m) = whole(x) {
                    int = int.and_then(|i| i.checked_mul(m));
                }
            }
            Shortcut::Jump(_) => unreachable!("handled above"),
        }
    }
    if let Some((tok, ..)) = pending {
        return err(
            tok,
            format!("`{}` must be followed by a number", card.token_text(tok)),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use migjorn_syntax::{CardKind, Cst};

    fn card(values: &str) -> Card {
        Cst::new_card(CardKind::Data, format!("e4 {values}\n"))
    }

    fn values_of(c: &Card) -> Values<'_> {
        let first = sig(c, 0).unwrap();
        Values::new(c, first + 1, c.tokens().len())
    }

    fn numbers(values: &str) -> Result<Vec<f64>, String> {
        let c = card(values);
        values_of(&c).numbers().map_err(|e| e.message)
    }

    fn close(got: &[f64], want: &[f64]) {
        assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
        for (a, b) in got.iter().zip(want) {
            assert!(
                (a - b).abs() <= 1e-5 * b.abs().max(1.0),
                "{got:?} vs {want:?}"
            );
        }
    }

    // Every expectation below is what MCNP 6.2 and 6.3 print for the same
    // list on an `E4` / `T4` / `VOL` card.

    #[test]
    fn repeat_interpolate_multiply() {
        close(&numbers("1 2r").unwrap(), &[1.0, 1.0, 1.0]);
        close(&numbers("1 i 3").unwrap(), &[1.0, 2.0, 3.0]);
        close(
            &numbers("1 2i 4 2i 10").unwrap(),
            &[1., 2., 3., 4., 6., 8., 10.],
        );
        close(&numbers("1 0i 2").unwrap(), &[1.0, 2.0]);
        close(&numbers("1 0r 2").unwrap(), &[1.0, 2.0]);
        close(&numbers("1 2m 2m").unwrap(), &[1.0, 2.0, 4.0]);
        close(&numbers("1 1e1m").unwrap(), &[1.0, 10.0]);
        close(&numbers("1 2 2 -2m").unwrap(), &[1.0, 2.0, 2.0, -4.0]);
        close(
            &numbers("1 2 1.5m 2r 5").unwrap(),
            &[1., 2., 3., 3., 3., 5.],
        );
        close(&numbers("-10 1i 10").unwrap(), &[-10.0, 0.0, 10.0]);
    }

    #[test]
    fn log_interpolation() {
        close(
            &numbers("1 2log 100").unwrap(),
            &[1.0, 4.64159, 21.5443, 100.0],
        );
        close(
            &numbers("1 2ILOG 100").unwrap(),
            &[1.0, 4.64159, 21.5443, 100.0],
        );
        close(&numbers("1 1ILog 100").unwrap(), &[1.0, 10.0, 100.0]);
        close(&numbers("1 ilog 100").unwrap(), &[1.0, 100.0]);
        close(&numbers("1 0log 5").unwrap(), &[1.0, 5.0]);
        close(&numbers("-100 1log -1").unwrap(), &[-100.0, -10.0, -1.0]);
        close(
            &numbers("1 2m 2log 100").unwrap(),
            &[1., 2., 7.36806, 27.1442, 100.],
        );
        // a log interpolation starts from the `M` result
        close(
            &numbers("1 2i 4 1.5m 1log 10").unwrap(),
            &[1., 2., 3., 4., 6., 7.74597, 10.],
        );
        assert!(numbers("-1 1log 100").unwrap_err().contains("same sign"));
        assert!(numbers("0 1log 100").unwrap_err().contains("same sign"));
        assert!(numbers("1 log 100").unwrap_err().contains("not a number"));
    }

    #[test]
    fn linear_interpolation_after_a_fractional_multiply() {
        // From the value before `1.5M` when the gap divides evenly...
        close(&numbers("4 1.5m 1i 30").unwrap(), &[4.0, 6.0, 17.0, 30.0]);
        close(&numbers("2 1.5m 1i 10").unwrap(), &[2.0, 3.0, 6.0, 10.0]);
        close(
            &numbers("1 2i 4 1.5m 3i 300").unwrap(),
            &[1., 2., 3., 4., 6., 78., 152., 226., 300.],
        );
        close(
            &numbers("10 1.5m 2i 30").unwrap(),
            &[10.0, 15.0, 20.0, 25.0, 30.0],
        );
        close(
            &numbers("4 1.75m 3i 20").unwrap(),
            &[4.0, 7.0, 8.0, 12.0, 16.0, 20.0],
        );
        // ...from the product when it does not.
        close(&numbers("4 1.5m 1i 31").unwrap(), &[4.0, 6.0, 18.5, 31.0]);
        close(
            &numbers("4 1.5m 2i 30").unwrap(),
            &[4.0, 6.0, 14.0, 22.0, 30.0],
        );
        close(
            &numbers("4 1.5m 1i 30.5").unwrap(),
            &[4.0, 6.0, 18.25, 30.5],
        );
        close(
            &numbers("1 1.5m 3i 10").unwrap(),
            &[1., 1.5, 3.625, 5.75, 7.875, 10.],
        );
        // a whole multiplier updates the integer copy, a fractional one does not
        close(
            &numbers("2 1.5m 2m 1i 30").unwrap(),
            &[2.0, 3.0, 6.0, 17.0, 30.0],
        );
        close(
            &numbers("1 1i 3 2m 1.5m 1i 20").unwrap(),
            &[1., 2., 3., 6., 9., 13., 20.],
        );
        close(
            &numbers("1 2.4m 2.5m 1i 30").unwrap(),
            &[1.0, 2.4, 6.0, 18.0, 30.0],
        );
        // a repeat leaves it alone, a non-integer value clears it
        close(
            &numbers("1 2 1.5m 1r 1i 10").unwrap(),
            &[1., 2., 3., 3., 6., 10.],
        );
        close(&numbers("1.5 2m 1i 10").unwrap(), &[1.5, 3.0, 6.5, 10.0]);
        // whole by value, not by spelling
        close(
            &numbers("4.0 1.5m 1i 3e1").unwrap(),
            &[4.0, 6.0, 17.0, 30.0],
        );
        close(&numbers("-8 0.5m 1i 1").unwrap(), &[-8.0, -4.0, -1.5, 1.0]);
        close(
            &numbers("-21 0.5m 1i 1").unwrap(),
            &[-21.0, -10.5, -10.0, 1.0],
        );
    }

    #[test]
    fn jumps() {
        let c = card("1 2j 4");
        assert_eq!(
            values_of(&c).expand().unwrap(),
            vec![Some(1.0), None, None, Some(4.0)]
        );
        let c = card("10j 11");
        assert_eq!(values_of(&c).expand().unwrap().len(), 11);
        let c = card("1 j");
        assert_eq!(values_of(&c).expand().unwrap(), vec![Some(1.0), None]);
        assert!(numbers("1 2j 4").unwrap_err().contains("`2j`"));
    }

    #[test]
    fn what_mcnp_rejects_is_an_error() {
        let err = |s: &str| numbers(s).unwrap_err();
        assert!(err("2r 5").contains("no value before"));
        assert!(err("1 2.5r").contains("not a number"));
        assert!(err("1 1.0e0i 3").contains("not a number"));
        assert!(err("1 2i 3i 10").contains("must be followed by a number"));
        assert!(err("1 1i 2r 10").contains("must be followed by a number"));
        assert!(err("1 1i 3m").contains("must be followed by a number"));
        assert!(err("1 2j 1.5m").contains("cannot follow a `J`"));
        assert!(err("1 2j 1r").contains("cannot follow a `J`"));
        assert!(err("1 1j 1i 4").contains("cannot follow a `J`"));
        assert!(err("1 m").contains("not a number"));
        // MCNP drops a trailing interpolation silently; it reads as a mistake
        assert!(err("1 2m 1i").contains("must be followed by a number"));
        assert!(err("1 x").contains("`x` is not a number"));
    }

    #[test]
    fn huge_counts_do_not_allocate() {
        assert!(numbers("1 100000000r")
            .unwrap_err()
            .contains("expands past"));
        let c = card("100000000j");
        assert!(values_of(&c).expand().is_err());
    }

    fn entries(text: &str, keywords: &[&str]) -> Result<Vec<(usize, String)>, String> {
        let c = Cst::new_card(CardKind::Data, format!("{text}\n"));
        let first = sig(&c, 0).unwrap();
        keyword_entries(&c, first + 1, keywords)
            .map(|v| {
                v.iter()
                    .map(|e| (e.keyword, e.values.words().collect::<Vec<_>>().join(" ")))
                    .collect()
            })
            .map_err(|e| e.message)
    }

    #[test]
    fn keyword_entries_split_on_the_given_keywords() {
        let kw = ["geom", "imesh", "iints", "out", "origin"];
        assert_eq!(
            entries(
                "fmesh4 geom=cyl imesh 1 2r iints=2 3 & $ c\n     4 OUT ij",
                &kw
            )
            .unwrap(),
            vec![
                (0, "cyl".to_owned()),
                (1, "1 2r".to_owned()),
                (2, "2 3 4".to_owned()),
                (3, "ij".to_owned()),
            ]
        );
        // `=` is optional, values may be empty, keywords inside `( )` are values
        assert_eq!(
            entries("x origin = 1 2 3 out", &kw).unwrap(),
            vec![(4, "1 2 3".to_owned()), (3, String::new())]
        );
        assert_eq!(
            entries("x imesh (out 1)", &kw).unwrap(),
            vec![(1, "( out 1 )".to_owned())]
        );
        assert!(entries("x 3 imesh 1", &kw)
            .unwrap_err()
            .contains("before any keyword"));
        assert!(entries("x imesh 1 IMESH 2", &kw)
            .unwrap_err()
            .contains("IMESH"));
        assert_eq!(entries("x", &kw).unwrap(), vec![]);
    }

    #[test]
    fn values_text_and_span_cover_the_words() {
        let c = Cst::new_card(
            CardKind::Data,
            "fmesh4 imesh 1 2r $ note\n    4 out ij\n".to_owned(),
        );
        let e = keyword_entries(&c, 1, &["imesh", "out"]).unwrap();
        assert_eq!(e[0].values.text(), "1 2r $ note\n    4");
        assert_eq!(e[0].values.len(), 3);
        assert_eq!(e[0].values.numbers().unwrap(), vec![1.0, 1.0, 1.0, 4.0]);
        assert_eq!(&c.text()[e[1].values.span()], "ij");
    }
}
