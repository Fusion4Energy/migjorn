//! Data cards that hold one entry per cell (`IMP:n`, `VOL`, `U`, `FILL`, ...)
//! or per surface (`AREA`), by position, horizontally or in a vertical-format
//! block. Removing a cell must remove its entry from each, or every later
//! cell silently takes its neighbour's value.

use migjorn_syntax::{Card, CardKind, SyntaxKind};
use std::ops::Range;

use crate::model::Model;
use crate::refs::{self, Vector};
use crate::scan::{kind_at, parse_float, sig};
use crate::values::Shortcut;
use crate::view::DataCard;
use crate::{cell, data, surface};

/// A data card holding an entry for the removed cell or surface.
enum Target {
    /// `IMP:n 1 1 0`: values from token `from`.
    Horizontal { slot: u32, from: usize },
    /// A card of a vertical-format block: the `#` card (whose first line is
    /// the header) or a row card after it.
    Vertical { slot: u32, is_header: bool },
}

impl Model {
    /// Data cards holding one entry per cell, by position (`IMP:n`, `VOL`,
    /// `U`, ...), and the `#` card of each vertical-format block of them, in
    /// file order. Adding a cell leaves these as they are: give the new cell
    /// its entries, or (inserted before other cells) the cells after it read
    /// their neighbour's.
    pub fn per_cell_cards(&self) -> Vec<DataCard<'_>> {
        self.vector_card_views(Vector::Cell)
    }

    /// [`Model::per_cell_cards`] for surfaces (`AREA`).
    pub fn per_surface_cards(&self) -> Vec<DataCard<'_>> {
        self.vector_card_views(Vector::Surface)
    }

    fn vector_card_views(&self, vector: Vector) -> Vec<DataCard<'_>> {
        self.vector_cards(vector)
            .into_iter()
            .filter_map(|t| match t {
                Target::Horizontal { slot, .. }
                | Target::Vertical {
                    slot,
                    is_header: true,
                } => Some(DataCard::new(self, slot)),
                Target::Vertical { .. } => None,
            })
            .collect()
    }

    /// Drop the entry of the cell or surface at `slot` from every data card
    /// that holds one per cell or per surface. Called before it is removed.
    pub(crate) fn drop_vector_entries(&mut self, slot: u32) {
        let Some(card) = self.cst.card(slot) else {
            return;
        };
        let (vector, id) = match card.kind() {
            CardKind::Cell => (Vector::Cell, cell::layout(card).id),
            CardKind::Surface => (Vector::Surface, surface::layout(card).id),
            _ => return,
        };
        let kind = card.kind();
        let targets = self.vector_cards(vector);
        if targets.is_empty() {
            return;
        }
        let Some(at) = self.cst.position_of(slot) else {
            return;
        };
        let position = (0..at)
            .filter(|&i| self.cst.at(i).is_some_and(|c| c.kind() == kind))
            .count();

        let mut block: Vec<(u32, bool)> = Vec::new();
        for target in targets {
            match target {
                Target::Horizontal { slot, from } => {
                    let card = self.cst.card(slot).expect("listed");
                    if let Some((range, new)) = drop_entry(card, from, position) {
                        self.cst.card_mut(slot).expect("listed").splice(range, &new);
                    }
                }
                Target::Vertical { slot, is_header } => {
                    if is_header && !block.is_empty() {
                        self.drop_row(&std::mem::take(&mut block), position, id);
                    }
                    block.push((slot, is_header));
                }
            }
        }
        if !block.is_empty() {
            self.drop_row(&block, position, id);
        }
    }

    /// The data cards holding one entry per `vector`, in file order.
    fn vector_cards(&self, vector: Vector) -> Vec<Target> {
        // The data block is last; finding its start from the end costs the
        // data cards, not the whole model.
        let start = self
            .cst
            .end_of_block(CardKind::Surface)
            .or_else(|| self.cst.end_of_block(CardKind::Cell))
            .unwrap_or(0);
        let mut out = Vec::new();
        let mut open = false;
        for i in start..self.cst.len() {
            let Some(card) = self.cst.at(i).filter(|c| c.kind() == CardKind::Data) else {
                continue;
            };
            match data::head(card) {
                Some(head) => {
                    open = false;
                    if refs::vector(&head.mnemonic) == Some(vector) {
                        out.push(Target::Horizontal {
                            slot: card.slot(),
                            from: head.values_start,
                        });
                    }
                }
                None => match sig(card, 0).and_then(|k| kind_at(card, k)) {
                    Some(SyntaxKind::Hash) => {
                        open = refs::vertical_rows_are(card) == vector;
                        if open {
                            out.push(Target::Vertical {
                                slot: card.slot(),
                                is_header: true,
                            });
                        }
                    }
                    Some(SyntaxKind::Number) if open => out.push(Target::Vertical {
                        slot: card.slot(),
                        is_header: false,
                    }),
                    _ => open = false,
                },
            }
        }
        out
    }

    /// Remove one row of a vertical-format block: the row led by `id` if its
    /// rows carry ids, else the `position`-th row. A row that is a card of its
    /// own goes with it; a row on a continuation line of another card is cut
    /// from that card.
    fn drop_row(&mut self, block: &[(u32, bool)], position: usize, id: Option<i64>) {
        let header = self.cst.card(block[0].0).expect("listed");
        let columns = refs::vertical_columns(header);
        // (slot, byte range of the line, whether it is the card's only row)
        let mut rows: Vec<(u32, Range<usize>, Option<i64>, bool)> = Vec::new();
        for &(slot, is_header) in block {
            let card = self.cst.card(slot).expect("listed");
            let lines = refs::lines(card);
            let own = lines.len() - usize::from(is_header);
            for line in lines.iter().skip(usize::from(is_header)) {
                let lead = (line.len() == columns + 1)
                    .then(|| crate::scan::int_at(card, line[0]))
                    .flatten();
                rows.push((slot, line_span(card, line), lead, own == 1 && !is_header));
            }
        }
        let with_ids = rows.iter().all(|r| r.2.is_some());
        let found = if with_ids {
            rows.iter().find(|r| r.2.is_some() && r.2 == id)
        } else {
            rows.get(position)
        };
        let Some((slot, span, _, whole)) = found.cloned() else {
            return;
        };
        if whole {
            self.cst.remove_slot(slot);
        } else {
            self.cst.card_mut(slot).expect("listed").splice(span, "");
        }
    }
}

/// Byte range of the line holding the tokens `line`, its terminator included.
fn line_span(card: &Card, line: &[usize]) -> Range<usize> {
    let text = card.text();
    let first = card.tokens()[line[0]].start as usize;
    let last = card.tokens()[line[line.len() - 1]].end() as usize;
    let start = text[..first].rfind('\n').map_or(0, |i| i + 1);
    let end = text[last..].find('\n').map_or(text.len(), |i| last + i + 1);
    start..end
}

/// One entry-holding word of a value list, with the parenthesised group that
/// follows it (`7 (5)` in a `FILL` card is one entry).
struct Item {
    words: Range<usize>,
    count: usize,
    shortcut: Option<Shortcut>,
}

/// The edit dropping entry `p` from the values of `card` starting at token
/// `from`: a byte range of the card's text and its replacement. `None` when
/// the list is shorter than `p` (MCNP takes defaults past its end) or cannot
/// be read.
fn drop_entry(card: &Card, from: usize, p: usize) -> Option<(Range<usize>, String)> {
    let mut words = Vec::new();
    let mut i = from;
    while let Some(k) = sig(card, i) {
        words.push(k);
        i = k + 1;
    }
    let mut items: Vec<Item> = Vec::new();
    let mut w = 0;
    while w < words.len() {
        let k = words[w];
        if kind_at(card, k) == Some(SyntaxKind::LParen) {
            let close =
                (w..words.len()).find(|&j| kind_at(card, words[j]) == Some(SyntaxKind::RParen))?;
            items.last_mut()?.words.end = close + 1;
            w = close + 1;
            continue;
        }
        let text = card.token_text(k);
        let shortcut = Shortcut::parse(text);
        let count = match shortcut {
            Some(Shortcut::Repeat(n) | Shortcut::Jump(n)) => n,
            Some(Shortcut::Interpolate { n, .. }) => n,
            Some(Shortcut::Multiply(_)) => 1,
            None if parse_float(text).is_some() => 1,
            None => return None,
        };
        items.push(Item {
            words: w..w + 1,
            count,
            shortcut,
        });
        w += 1;
    }

    let mut seen = 0;
    let at = items.iter().position(|it| {
        seen += it.count;
        seen > p
    })?;
    let item = &items[at];
    let next = items.get(at + 1).and_then(|it| it.shortcut);
    let after_interp =
        at > 0 && matches!(items[at - 1].shortcut, Some(Shortcut::Interpolate { .. }));
    let tok = |w: usize| words[w];
    let span = |r: &Range<usize>| {
        card.tokens()[tok(r.start)].start as usize..card.tokens()[tok(r.end - 1)].end() as usize
    };

    match item.shortcut {
        Some(Shortcut::Repeat(n) | Shortcut::Jump(n)) if n > 1 => Some((
            span(&item.words),
            recount(card.token_text(tok(item.words.start)), n - 1),
        )),
        Some(Shortcut::Repeat(_) | Shortcut::Jump(_)) => {
            Some((delete(card, span(&item.words)), String::new()))
        }
        None | Some(Shortcut::Multiply(_)) => match next {
            // `v 3R` reads as four `v`: drop one of the repeats instead.
            Some(Shortcut::Repeat(n)) => {
                let r = &items[at + 1].words;
                Some(if n > 1 {
                    (span(r), recount(card.token_text(tok(r.start)), n - 1))
                } else {
                    (delete(card, span(r)), String::new())
                })
            }
            Some(Shortcut::Interpolate { .. } | Shortcut::Multiply(_)) => expanded(card, &words, p),
            _ if after_interp => expanded(card, &words, p),
            _ => Some((delete(card, span(&item.words)), String::new())),
        },
        Some(Shortcut::Interpolate { .. }) => expanded(card, &words, p),
    }
}

/// `3R` with a new count, keeping the letters as written (`2R`, `4j`).
fn recount(text: &str, n: usize) -> String {
    let letters = text.trim_start_matches(|c: char| c.is_ascii_digit());
    format!("{n}{letters}")
}

/// The whole list written out without entry `p`: what an interpolation or a
/// multiplication that depends on it leaves no other way to write.
fn expanded(card: &Card, words: &[usize], p: usize) -> Option<(Range<usize>, String)> {
    let values = crate::values::expand(card, words).ok()?;
    let text = values
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != p)
        .map(|(_, v)| match v {
            Some(v) => format!("{v}"),
            None => "J".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    let first = card.tokens()[*words.first()?].start as usize;
    let last = card.tokens()[*words.last()?].end() as usize;
    Some((first..last, text))
}

/// The bytes to cut to delete `range` from its line: the words and the
/// spaces after them, or before them at the end of a line, or the whole line
/// when nothing else is on it (a blank line would end the data block).
fn delete(card: &Card, range: Range<usize>) -> Range<usize> {
    let text = card.text();
    let line_start = text[..range.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[range.end..]
        .find('\n')
        .map_or(text.len(), |i| range.end + i);
    let before = &text[line_start..range.start];
    let after = &text[range.end..line_end];
    if before.trim().is_empty() && after.trim().is_empty() && line_start > 0 {
        return line_start..(line_end + 1).min(text.len());
    }
    let trailing = after.len() - after.trim_start_matches([' ', '\t']).len();
    if after.trim().is_empty() {
        let leading = before.len() - before.trim_end_matches([' ', '\t']).len();
        range.start - leading..range.end
    } else {
        range.start..range.end + trailing
    }
}

#[cfg(test)]
mod tests {
    use crate::Model;

    /// Cells 1..=4, surface 1 and 2, then `data`.
    fn model(data: &str) -> Model {
        Model::parse(&format!(
            "t\n1 0 -1\n2 0 1 -2\n3 0 2\n4 0 2\n\n1 so 1\n2 so 2\n\nm1 1001 1\n{data}"
        ))
    }

    fn remove_cell(data: &str, id: i64) -> String {
        let mut m = model(data);
        let slot = m.cell(id).unwrap().slot();
        assert!(m.remove_card(slot));
        let out = m.to_source();
        out[out.find("m1 1001 1\n").unwrap() + 10..].to_owned()
    }

    #[test]
    fn removing_a_cell_drops_its_entries() {
        assert_eq!(
            remove_cell("imp:n 1 2 3 0\nvol 5 6 7 8\n", 2),
            "imp:n 1 3 0\nvol 5 7 8\n"
        );
        // a parenthesised transform belongs to the entry before it
        assert_eq!(remove_cell("fill 0 7 (5) 0 0\n", 2), "fill 0 0 0\n");
        // a list shorter than the cell's position is left alone
        assert_eq!(remove_cell("vol 5 6\n", 4), "vol 5 6\n");
        // the last entry on a line, and a whole continuation line
        assert_eq!(
            remove_cell("imp:n 1 2\n      3 0\n", 2),
            "imp:n 1\n      3 0\n"
        );
        assert_eq!(
            remove_cell("imp:n 1 1\n      3\n      0\n", 3),
            "imp:n 1 1\n      0\n"
        );
        // other data cards are untouched
        assert_eq!(remove_cell("mode n\nnps 10\n", 2), "mode n\nnps 10\n");
    }

    #[test]
    fn removing_a_cell_counts_shortcuts() {
        assert_eq!(remove_cell("imp:n 1 3R\n", 2), "imp:n 1 2R\n");
        assert_eq!(remove_cell("imp:n 1 1R 0 0\n", 1), "imp:n 1 0 0\n");
        assert_eq!(remove_cell("vol 5 2J 8\n", 3), "vol 5 1J 8\n");
        assert_eq!(remove_cell("vol 5 J 7 8\n", 2), "vol 5 7 8\n");
        // an interpolation that depends on the entry is written out
        assert_eq!(remove_cell("vol 1 2I 4\n", 2), "vol 1 3 4\n");
        assert_eq!(remove_cell("vol 1 1I 3 9\n", 3), "vol 1 2 9\n");
    }

    #[test]
    fn removing_a_cell_drops_its_vertical_row() {
        // rows led by ids: the cell's own row, wherever it is
        let rows = "#  imp:n  vol\n4  0  1\n1  1  1\n2  1  1\n3  1  1\n";
        assert_eq!(
            remove_cell(rows, 2),
            "#  imp:n  vol\n4  0  1\n1  1  1\n3  1  1\n"
        );
        // positional rows on continuation lines of the `#` card
        let rows = "#  imp:n  vol\n      1  1\n      1  2\n      1  3\n      0  4\n";
        assert_eq!(
            remove_cell(rows, 2),
            "#  imp:n  vol\n      1  1\n      1  3\n      0  4\n"
        );
    }

    #[test]
    fn removing_a_surface_drops_its_area() {
        let mut m = model("area 3 4\n");
        let slot = m.surface(1).unwrap().slot();
        m.remove_card(slot);
        assert!(m.to_source().ends_with("area 4\n"), "{}", m.to_source());
    }
}

#[cfg(test)]
mod listing_tests {
    #[test]
    fn per_cell_cards_are_listed() {
        let m = crate::Model::parse("t\n1 0 -1\n\n1 SO 5\n\nimp:n 1\narea 2\n#  vol\n1 1\n");
        let names: Vec<_> = m.per_cell_cards().iter().map(|c| c.name()).collect();
        assert_eq!(names, [Some("imp"), None]);
        assert_eq!(m.per_surface_cards().len(), 1);
    }
}
