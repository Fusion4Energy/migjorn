//! In-card value edits (milestone M2).
//!
//! Every method here mutates exactly one card by splicing its own `text` and
//! fixing that card's token spans — never re-lexing or re-parsing the file, and
//! never touching a second card. Most of these edits do not change any defined
//! id, so the model's id indices stay valid without maintenance; the
//! `set_*_id` methods are the exception — they do change a defined id, so they
//! additionally patch that one index entry, still without touching any other
//! card (in particular, they do not move references the way `renumber_*`
//! does — see each method's doc comment).
//!
//! Writes are addressed by stable `slot` (the anchor a live view resolves
//! through), so a view can hand its `slot` to the model and the edit lands on the
//! right card even after inserts/removes elsewhere.

use migjorn_syntax::{Card, CardKind, Cst};
use std::ops::Range;

use crate::data;
use crate::model::Model;
use crate::renumber::{remap_name, remap_token};
use crate::scan::{prev, sig};
use crate::{cell, surface};

/// Why an edit could not be applied. Reads never fail (they project a best-effort
/// value); edits do, because the caller asked to change a field that isn't there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    /// The slot resolves to a removed card, or a card of the wrong kind for this
    /// edit (e.g. `set_cell_material` on a surface).
    WrongKind,
    /// The addressed field or index does not exist on this card (density on a
    /// void cell, coefficient index past the end, entry past the last one).
    NoSuchField,
    /// There is no block of the relevant kind to add the new card into (e.g.
    /// `add_cell` on a model that has no cell block at all).
    NoBlock,
    /// The new value cannot be written: the message says why.
    Invalid(String),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = match self {
            EditError::WrongKind => "card is missing or is not the right kind for this edit",
            EditError::NoSuchField => "the addressed field does not exist on this card",
            EditError::NoBlock => "the model has no block of this kind to add the card into",
            EditError::Invalid(why) => why,
        };
        f.write_str(msg)
    }
}

impl std::error::Error for EditError {}

/// Format a number the way MCNP reads it back: the shortest round-trippable
/// decimal. Integral values print without a fractional part (`-1.0` -> `-1`),
/// which is valid MCNP and matches how these fields are usually written; very
/// small or large magnitudes take an exponent (`1e-6`, not `0.000001`).
fn fmt_num(v: f64) -> String {
    // Rust's float formatting is already shortest-round-trip, both ways.
    let a = v.abs();
    if a != 0.0 && a.is_finite() && !(1e-4..1e15).contains(&a) {
        format!("{v:e}")
    } else {
        format!("{v}")
    }
}

/// Byte offset of a card's content end — before its `\r\n` / `\n` terminator.
fn content_end(text: &str) -> usize {
    let b = text.as_bytes();
    let mut e = b.len();
    if e > 0 && b[e - 1] == b'\n' {
        e -= 1;
        if e > 0 && b[e - 1] == b'\r' {
            e -= 1;
        }
    }
    e
}

/// Byte offset just past the last non-trivia token (so an append lands before any
/// trailing `$` comment).
fn last_significant_end(card: &migjorn_syntax::Card) -> Option<usize> {
    card.tokens()
        .iter()
        .rposition(|t| !t.is_trivia())
        .map(|i| card.tokens()[i].end() as usize)
}

/// Byte range spanning a parameter exactly as written — `[*]key[:particle][=]value`
/// — the leading `*` included for a starred parameter, since that is part of
/// the key, not the value `set_cell_param` touches. Shared by
/// `remove_cell_param` (which deletes it) and `set_fill` (which overwrites it
/// wholesale, since changing `starred` moves the key, not just the value).
fn param_span(card: &Card, p: &cell::CellParam) -> Range<usize> {
    let toks = card.tokens();
    let start = if p.starred {
        prev(card, p.key_token).map_or(toks[p.key_token].start as usize, |i| toks[i].start as usize)
    } else {
        toks[p.key_token].start as usize
    };
    let end = if p.value_tokens.end > p.value_tokens.start {
        toks[p.value_tokens.end - 1].end() as usize
    } else {
        toks[p.key_token].end() as usize
    };
    start..end
}

/// Where to land an edit when a cell's geometry has no terms to anchor on
/// (it's empty): before whatever follows immediately — typically a keyword
/// parameter — with a trailing separator, or, if nothing follows at all,
/// after the last significant token with a leading one, like
/// `add_cell_param`. Shared by `insert_geometry_term` and `set_cell_geometry`.
fn empty_geometry_anchor(
    card: &migjorn_syntax::Card,
    l: &cell::CellLayout,
    text: &str,
) -> (usize, String) {
    match card.tokens().get(l.geometry.start) {
        Some(t) => (t.start as usize, format!("{text} ")),
        None => {
            let at = last_significant_end(card).unwrap_or_else(|| content_end(card.text()));
            (at, format!(" {text}"))
        }
    }
}

/// The bytes to delete to take `range` out of a card's `text` cleanly: with
/// the blanks before it when something precedes it on its line, or else the
/// blanks after it. When nothing else is left on the line, the whole line
/// goes — MCNP would read a line of blanks as the end of the block — along
/// with a `&` that continued the line before onto it, if it was the last.
fn removal_range(text: &str, range: Range<usize>) -> Range<usize> {
    let b = text.as_bytes();
    let blank = |c: u8| c == b' ' || c == b'\t';
    let mut ls = range.start;
    while ls > 0 && blank(b[ls - 1]) {
        ls -= 1;
    }
    let mut re = range.end;
    while re < b.len() && blank(b[re]) {
        re += 1;
    }
    let line_start = ls == 0 || b[ls - 1] == b'\n';
    if !line_start {
        return ls..range.end;
    }
    let eol = if b[re..].starts_with(b"\r\n") {
        Some(2)
    } else if b.get(re) == Some(&b'\n') {
        Some(1)
    } else if re == b.len() {
        Some(0)
    } else {
        None
    };
    match eol {
        Some(eol) if ls > 0 => {
            let rest = &text[re + eol..];
            if rest.trim().is_empty() {
                // The card's last line: keep its terminator, and drop a `&`
                // on the line before that now continues onto nothing.
                let prev = &text[..ls - 1];
                let prev = prev.strip_suffix('\r').unwrap_or(prev);
                let trimmed = prev.trim_end_matches([' ', '\t']);
                if let Some(before_amp) = trimmed.strip_suffix('&') {
                    let start = before_amp.trim_end_matches([' ', '\t']).len();
                    return start..re;
                }
            }
            ls..re + eol
        }
        _ => range.start..re,
    }
}

/// The key of a cell parameter written as text: `imp:n` of `imp:n=1`, `fill`
/// of `*fill=2 (3)`, `vol` of `vol 3`; lowercased.
fn param_key(text: &str) -> String {
    let text = text.trim().trim_start_matches('*');
    let end = text
        .find(|c: char| c == '=' || c.is_whitespace())
        .unwrap_or(text.len());
    text[..end].to_ascii_lowercase()
}

fn join_nums(values: &[f64]) -> String {
    let mut out = String::new();
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(&fmt_num(*v));
    }
    out
}

impl Model {
    // --- cells --------------------------------------------------------------

    /// Rewrite this cell's own id. Local to this card only — unlike
    /// [`Model::renumber`], it does **not** move any `#<id>`/
    /// `LIKE <id> BUT` reference elsewhere in the file. Safe to use on a cell
    /// nothing references yet — e.g. right after `add_cell(source.text)`, to
    /// clone a cell under a new id; used on an already-referenced cell, those
    /// references go dangling — [`Model::validate`] will report them. Use
    /// `renumber` instead when references should move with the
    /// definition.
    pub(crate) fn set_cell_id(&mut self, slot: u32, new_id: i64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let id_tok = sig(card, 0).ok_or(EditError::NoSuchField)?;
        let old_id = cell::layout(card).id;
        let new_text =
            remap_token(card.token_text(id_tok), &|_| new_id).ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(id_tok, &new_text);
        if let Some(old) = old_id {
            if self.cell_index.get(&old) == Some(&slot) {
                self.cell_index.remove(&old);
            }
        }
        self.cell_index.entry(new_id).or_insert(slot);
        Ok(())
    }

    /// Set a cell's material number, crossing the void boundary as needed.
    ///
    /// Void (`0`) has no density field, a real material has one, so this is not
    /// always a token swap: going void -> real inserts a placeholder density, and
    /// real -> void drops the density field. The geometry and trailing parameters
    /// are untouched either way.
    pub(crate) fn set_cell_material(&mut self, slot: u32, material: i64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let mat_tok = l.material_tok.ok_or(EditError::NoSuchField)?;
        let mat_span = card.tokens()[mat_tok].range();
        let density_end = l.density_tok.map(|d| card.tokens()[d].range().end);

        let currently_void = l.material == Some(0);
        let becoming_void = material == 0;
        let target = self.cst.card_mut(slot).unwrap();

        match (currently_void, becoming_void) {
            // Plain swap: void stays void, or real stays real (density kept).
            (false, false) | (true, true) => {
                target.set_token_text(mat_tok, &material.to_string());
            }
            // void -> real: the material token grows into `<material> <density>`,
            // with a `0` placeholder the caller is expected to set next.
            (true, false) => {
                target.splice(mat_span, &format!("{material} 0"));
            }
            // real -> void: collapse `<material> <density>` down to just `0`.
            (false, true) => {
                let end = density_end.ok_or(EditError::NoSuchField)?;
                target.splice(mat_span.start..end, "0");
            }
        }
        Ok(())
    }

    /// Set a cell's density. Only meaningful on a non-void cell — a void cell has
    /// no density field, so this reports [`EditError::NoSuchField`] rather than
    /// inventing one (set the material first).
    pub(crate) fn set_cell_density(&mut self, slot: u32, density: f64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        if l.material == Some(0) {
            let cell =
                l.id.map_or("the cell".to_owned(), |id| format!("cell {id}"));
            return Err(EditError::Invalid(format!(
                "{cell} is void, so it has no density: set its material first"
            )));
        }
        let dens_tok = l.density_tok.ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(dens_tok, &fmt_num(density));
        Ok(())
    }

    /// Set the value of a keyword parameter (`imp:n`, `vol`, `fill`, ...),
    /// matched case-insensitively by its qualified key, adding `key=value`
    /// when the cell has none (as [`Model::add_cell_param`] does, with its
    /// checks). Everything else on the card, including a trailing `$`
    /// comment, is preserved byte-for-byte.
    pub(crate) fn set_cell_param(
        &mut self,
        slot: u32,
        key: &str,
        value: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let params = cell::params(card, &l.params);
        let value = value.trim();
        let Some(p) = params
            .iter()
            .find(|p| p.qualified_key().eq_ignore_ascii_case(key.trim()))
        else {
            return self.add_cell_param(slot, &format!("{}={value}", key.trim()));
        };
        let toks = card.tokens();
        if p.value_tokens.start >= p.value_tokens.end {
            // A bare keyword: give it a value.
            let at = param_span(card, p).end;
            self.cst
                .card_mut(slot)
                .unwrap()
                .splice(at..at, &format!("={value}"));
            return Ok(());
        }
        let from = toks[p.value_tokens.start].start as usize;
        let to = toks[p.value_tokens.end - 1].end() as usize;
        self.cst.card_mut(slot).unwrap().splice(from..to, value);
        Ok(())
    }

    /// Set (or, with `None`, remove) the importance of `particle` on a cell:
    /// the `IMP:` parameter naming it, added when there is none. An `IMP:`
    /// naming several particles (`imp:n,p=1`) is not split:
    /// [`EditError::Invalid`], since changing one of them means rewriting it
    /// with `set_cell_param`.
    pub(crate) fn set_cell_importance(
        &mut self,
        slot: u32,
        particle: &str,
        value: Option<f64>,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let particle = particle.trim();
        let l = cell::layout(card);
        let found = cell::params(card, &l.params).into_iter().find(|p| {
            p.key.eq_ignore_ascii_case("imp")
                && p.particle
                    .as_deref()
                    .is_some_and(|list| crate::param::names_particle(list, particle))
        });
        let Some(p) = found else {
            return match value {
                Some(v) => self.add_cell_param(slot, &format!("imp:{particle}={}", fmt_num(v))),
                None => Ok(()),
            };
        };
        let key = p.qualified_key();
        if p.particle.as_deref().is_some_and(|list| list.contains(',')) {
            return Err(EditError::Invalid(format!(
                "`{key}` sets several particles at once; change it with set_param(\"{key}\", ...)"
            )));
        }
        match value {
            Some(v) => self.set_cell_param(slot, &key, &fmt_num(v)),
            None => self.remove_cell_param(slot, &key).map(drop),
        }
    }

    /// Replace one term of a cell's geometry expression with new literal text,
    /// addressed by its position in the term list [`crate::Cell::geometry`]
    /// returns (0-based; parentheses and unions count as terms there too). The
    /// replacement need not be the same length — `"124"` for `"123"`, or
    /// `"#457"` for `"#123"` — but the term count is unchanged; growing or
    /// shrinking the geometry is [`Model::insert_geometry_term`].
    pub(crate) fn set_geometry_term(
        &mut self,
        slot: u32,
        position: usize,
        text: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let spans = cell::walk_geometry_spans(card, &l.geometry);
        let (_, span) = spans.get(position).ok_or(EditError::NoSuchField)?;
        let toks = card.tokens();
        let from = toks[span.start].start as usize;
        let to = toks[span.end - 1].end() as usize;
        self.cst
            .card_mut(slot)
            .unwrap()
            .splice(from..to, text.trim());
        Ok(())
    }

    /// Insert a new term into a cell's geometry expression, addressed the same
    /// way as [`Model::set_geometry_term`]: `position` is where in the term list
    /// the new term lands, `position == terms.len()` appends after the last one
    /// — the same convention as `Vec::insert`. This is the one structural
    /// geometry primitive; anything else (wrapping in parentheses, adding a
    /// union or a cell complement) composes from repeated calls, e.g. hashing a
    /// cell's geometry with cell 123:
    ///
    /// ```ignore
    /// let n = model.cell(id).unwrap().geometry().len();
    /// model.insert_geometry_term(slot, 0, "(")?;
    /// model.insert_geometry_term(slot, n + 1, ")")?;
    /// model.insert_geometry_term(slot, n + 2, "#123")?;
    /// ```
    ///
    /// `n` is read once, before any insert, since each insert grows the term
    /// list by the one term it adds.
    pub(crate) fn insert_geometry_term(
        &mut self,
        slot: u32,
        position: usize,
        text: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let spans = cell::walk_geometry_spans(card, &l.geometry);
        if position > spans.len() {
            return Err(EditError::NoSuchField);
        }
        let toks = card.tokens();
        let text = text.trim();
        let (at, insert) = if position < spans.len() {
            let start = toks[spans[position].1.start].start as usize;
            (start, format!("{text} "))
        } else if let Some((_, last_span)) = spans.last() {
            let end = toks[last_span.end - 1].end() as usize;
            (end, format!(" {text}"))
        } else {
            empty_geometry_anchor(card, &l, text)
        };
        self.cst.card_mut(slot).unwrap().splice(at..at, &insert);
        Ok(())
    }

    /// Replace a cell's entire geometry expression with new literal text — the
    /// bulk counterpart to `set_geometry_term`/`insert_geometry_term`, for
    /// rebuilding a geometry from scratch rather than editing term by term
    /// (e.g. uniting several cells' geometries into one). Material, density
    /// and trailing keyword parameters are untouched.
    pub(crate) fn set_cell_geometry(&mut self, slot: u32, text: &str) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let spans = cell::walk_geometry_spans(card, &l.geometry);
        let toks = card.tokens();
        let text = text.trim();
        let (from, to, insert) = match (spans.first(), spans.last()) {
            (Some((_, first)), Some((_, last))) => {
                let from = toks[first.start].start as usize;
                let to = toks[last.end - 1].end() as usize;
                (from, to, text.to_owned())
            }
            _ => {
                let (at, insert) = empty_geometry_anchor(card, &l, text);
                (at, at, insert)
            }
        };
        self.cst.card_mut(slot).unwrap().splice(from..to, &insert);
        Ok(())
    }

    // --- surfaces -----------------------------------------------------------

    /// Rewrite this surface's own id (a leading `+` white-boundary marker, if
    /// present, survives — it lives inside the id token itself). Local to this
    /// card only — unlike [`Model::renumber`], it does **not** move
    /// any geometry reference to this surface elsewhere in the file. Safe on
    /// a surface nothing references yet; used on an already-referenced one,
    /// those references go dangling — [`Model::validate`] will report them.
    pub(crate) fn set_surface_id(&mut self, slot: u32, new_id: i64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        let id_tok = l.id_tok.ok_or(EditError::NoSuchField)?;
        let new_text =
            remap_token(card.token_text(id_tok), &|_| new_id).ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(id_tok, &new_text);
        if let Some(old) = l.id {
            if self.surface_index.get(&old) == Some(&slot) {
                self.surface_index.remove(&old);
            }
        }
        self.surface_index.entry(new_id).or_insert(slot);
        Ok(())
    }

    /// Set (or clear) a surface's leading `*` reflective-boundary marker.
    /// Setting `true` also clears any `+` white-boundary marker on the id —
    /// the two are mutually exclusive in MCNP; setting `false` only removes
    /// the `*` and leaves the id (and any white marker) untouched.
    pub(crate) fn set_surface_reflective(
        &mut self,
        slot: u32,
        value: bool,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        let id_tok = l.id_tok.ok_or(EditError::NoSuchField)?;
        let toks = card.tokens();
        let id_end = toks[id_tok].end() as usize;
        let id_text = card.token_text(id_tok).to_owned();
        let from = l
            .star_tok
            .map(|t| toks[t].start as usize)
            .unwrap_or(toks[id_tok].start as usize);

        let replacement = if value {
            let digits = id_text.strip_prefix('+').unwrap_or(&id_text);
            format!("*{digits}")
        } else {
            id_text
        };
        self.cst
            .card_mut(slot)
            .unwrap()
            .splice(from..id_end, &replacement);
        Ok(())
    }

    /// Set (or clear) a surface's leading `+` white-boundary marker (it lives
    /// inside the id token itself). Setting `true` also clears any `*`
    /// reflective marker — the two are mutually exclusive in MCNP; setting
    /// `false` only removes the `+` and leaves any `*` marker untouched.
    pub(crate) fn set_surface_white(&mut self, slot: u32, value: bool) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        let id_tok = l.id_tok.ok_or(EditError::NoSuchField)?;
        let toks = card.tokens();
        let id_start = toks[id_tok].start as usize;
        let id_end = toks[id_tok].end() as usize;
        let id_text = card.token_text(id_tok).to_owned();
        let digits = id_text.strip_prefix('+').unwrap_or(&id_text).to_owned();

        let (from, replacement) = if value {
            let from = l
                .star_tok
                .map(|t| toks[t].start as usize)
                .unwrap_or(id_start);
            (from, format!("+{digits}"))
        } else {
            (id_start, digits)
        };
        self.cst
            .card_mut(slot)
            .unwrap()
            .splice(from..id_end, &replacement);
        Ok(())
    }

    /// Replace one coefficient of a surface, addressed by position in the
    /// expanded list. With shortcuts in the list (`2R`), there is no single
    /// token to rewrite, so the whole list is written out.
    pub(crate) fn set_surface_coeff(
        &mut self,
        slot: u32,
        index: usize,
        value: f64,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        match surface::coeff_tokens(card, &l) {
            Some(toks) => {
                let tok = *toks.get(index).ok_or(EditError::NoSuchField)?;
                self.cst
                    .card_mut(slot)
                    .unwrap()
                    .set_token_text(tok, &fmt_num(value));
                Ok(())
            }
            None => {
                let mut values = surface::coeffs(card, &l).map_err(|e| {
                    EditError::Invalid(format!("the coefficients cannot be read: {e}"))
                })?;
                *values.get_mut(index).ok_or(EditError::NoSuchField)? = value;
                self.set_surface_coeffs(slot, &values)
            }
        }
    }

    /// Replace a surface's entire coefficient list. When the count is unchanged
    /// and every coefficient is a plain number, each token is rewritten in
    /// place (keeping its spacing); otherwise the whole list is respliced. A
    /// trailing inline comment after the coefficients is preserved.
    pub(crate) fn set_surface_coeffs(
        &mut self,
        slot: u32,
        values: &[f64],
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        if let Some(problem) =
            surface::mnemonic(card, &l).and_then(|m| surface::arity_problem(m, values.len()))
        {
            return Err(EditError::Invalid(problem));
        }
        if let Some(toks) = surface::coeff_tokens(card, &l).filter(|t| t.len() == values.len()) {
            if toks.is_empty() {
                return Err(EditError::NoSuchField);
            }
            let strings: Vec<String> = values.iter().map(|v| fmt_num(*v)).collect();
            let edits: Vec<(usize, &str)> = toks
                .iter()
                .zip(&strings)
                .map(|(&t, s)| (t, s.as_str()))
                .collect();
            self.cst.card_mut(slot).unwrap().rewrite_tokens(&edits);
            return Ok(());
        }
        let (from, to) = value_span(card, l.coeffs_start).ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .splice(from..to, &join_nums(values));
        Ok(())
    }

    /// Set (or clear) a surface's transform number. `Some(n)` sets it, inserting
    /// the field before the mnemonic if the surface had none; `None` removes it.
    /// A negative `n` marks a periodic surface and is written through verbatim.
    pub(crate) fn set_surface_transform(
        &mut self,
        slot: u32,
        transform: Option<i64>,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Surface {
            return Err(EditError::WrongKind);
        }
        let l = surface::layout(card);
        let toks = card.tokens();
        let mnemonic_start = l.mnemonic_tok.map(|m| toks[m].start as usize);
        let transform_start = l.transform_tok.map(|t| toks[t].start as usize);
        let target = self.cst.card_mut(slot).unwrap();

        match (transform, l.transform_tok) {
            (Some(n), Some(tok)) => target.set_token_text(tok, &n.to_string()),
            (Some(n), None) => {
                let at = mnemonic_start.ok_or(EditError::NoSuchField)?;
                target.splice(at..at, &format!("{n} "));
            }
            (None, Some(_)) => {
                // Drop the transform token and the whitespace up to the mnemonic.
                let start = transform_start.unwrap();
                let end = mnemonic_start.unwrap_or(start);
                target.splice(start..end, "");
            }
            (None, None) => {}
        }
        Ok(())
    }

    // --- materials ----------------------------------------------------------

    /// Rewrite this material's own id (`m1` -> `m501`; the alphabetic
    /// mnemonic's case is kept exactly as written). Local to this card only —
    /// unlike [`Model::renumber`], it does **not** move any cell
    /// `material=` field or `MTn`/`MXn` card that references it. Safe on a
    /// material nothing references yet; used on an already-referenced one,
    /// those references go dangling — [`Model::validate`] will report them.
    pub(crate) fn set_material_id(&mut self, slot: u32, new_id: i64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        let old_id = data::material_id(&head).ok_or(EditError::WrongKind)?;
        let new_text = remap_name(card.token_text(head.name_tok), &|_| new_id)
            .ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(head.name_tok, &new_text);
        if self.material_index.get(&old_id) == Some(&slot) {
            self.material_index.remove(&old_id);
        }
        self.material_index.entry(new_id).or_insert(slot);
        Ok(())
    }

    /// Set the fraction of one material entry, addressed by position. A negative
    /// fraction is by weight; the sign is written exactly as given.
    pub(crate) fn set_material_fraction(
        &mut self,
        slot: u32,
        entry: usize,
        value: f64,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        if data::material_id(&head).is_none() {
            return Err(EditError::WrongKind);
        }
        let (_, frac_tok) = *data::material_entry_tokens(card, &head)
            .get(entry)
            .ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(frac_tok, &fmt_num(value));
        Ok(())
    }

    /// Set the ZAID of one material entry, addressed by position. The library
    /// suffix is part of the string the caller supplies (`"1001.31c"`).
    pub(crate) fn set_material_zaid(
        &mut self,
        slot: u32,
        entry: usize,
        zaid: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        if data::material_id(&head).is_none() {
            return Err(EditError::WrongKind);
        }
        let (zaid_tok, _) = *data::material_entry_tokens(card, &head)
            .get(entry)
            .ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(zaid_tok, zaid);
        Ok(())
    }

    /// The head of the material card at `slot`, checked to be one.
    fn material_head(&self, slot: u32) -> Result<data::DataHead, EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        data::material_id(&head)
            .map(|_| head)
            .ok_or(EditError::WrongKind)
    }

    /// Append a `zaid fraction` entry after the last one, before any keyword.
    /// [`EditError::Invalid`] for a ZAID that is not `ZZAAA[.lib]`, or on a
    /// material with an unreadable entry (where the new one would land is
    /// unclear).
    pub(crate) fn add_material_entry(
        &mut self,
        slot: u32,
        zaid: &str,
        fraction: f64,
    ) -> Result<(), EditError> {
        let head = self.material_head(slot)?;
        let card = self.cst.card(slot).unwrap();
        let zaid = zaid.trim();
        let (za, _) = zaid.split_once('.').unwrap_or((zaid, ""));
        if za.is_empty() || !za.bytes().all(|b| b.is_ascii_digit()) {
            return Err(EditError::Invalid(format!(
                "`{zaid}` is not a ZAID (`ZZAAA` with an optional `.lib` suffix)"
            )));
        }
        if !data::material_entries(card, &head).1 {
            return Err(EditError::Invalid(format!(
                "material {} has an unreadable entry; fix it first",
                head.number.unwrap_or(0)
            )));
        }
        let entry = format!("{zaid} {}", fmt_num(fraction));
        let toks = card.tokens();
        let keywords = data::material_keywords_start(card, &head);
        let (at, insert) = match data::material_entry_tokens(card, &head).last() {
            Some(&(_, frac)) => (toks[frac].end() as usize, format!(" {entry}")),
            None if keywords < toks.len() => (toks[keywords].start as usize, format!("{entry} ")),
            None => (toks[head.name_tok].end() as usize, format!(" {entry}")),
        };
        self.cst.card_mut(slot).unwrap().splice(at..at, &insert);
        Ok(())
    }

    /// Remove material entry `entry` (0-based), its ZAID and fraction.
    pub(crate) fn remove_material_entry(
        &mut self,
        slot: u32,
        entry: usize,
    ) -> Result<(), EditError> {
        let head = self.material_head(slot)?;
        let card = self.cst.card(slot).unwrap();
        let entries = data::material_entry_tokens(card, &head);
        let &(zaid, frac) = entries.get(entry).ok_or_else(|| {
            EditError::Invalid(format!(
                "material {} has {} entries; there is no entry {entry}",
                head.number.unwrap_or(0),
                entries.len()
            ))
        })?;
        let toks = card.tokens();
        let range = removal_range(
            card.text(),
            toks[zaid].start as usize..toks[frac].end() as usize,
        );
        self.cst.card_mut(slot).unwrap().splice(range, "");
        Ok(())
    }

    /// Set a material keyword (`nlib`, `gas`, ...: one MCNP knows), replacing
    /// its value in place or appending `name=value`.
    pub(crate) fn set_material_keyword(
        &mut self,
        slot: u32,
        name: &str,
        value: &str,
    ) -> Result<(), EditError> {
        let head = self.material_head(slot)?;
        let from = data::material_keywords_start(self.cst.card(slot).unwrap(), &head);
        self.upsert_keyword(slot, from, &data::MATERIAL_KEYWORDS, name, value)
    }

    /// Remove a material keyword and its value; `false` if absent.
    pub(crate) fn remove_material_keyword(
        &mut self,
        slot: u32,
        name: &str,
    ) -> Result<bool, EditError> {
        let head = self.material_head(slot)?;
        let from = data::material_keywords_start(self.cst.card(slot).unwrap(), &head);
        self.drop_keyword(slot, from, &data::MATERIAL_KEYWORDS, name)
    }

    // --- transforms ---------------------------------------------------------

    /// Rewrite this transform's own id (`tr1` -> `tr501`; a leading `*` and
    /// the mnemonic's case are kept exactly as written). Local to this card
    /// only — unlike [`Model::renumber`], it does **not** move any
    /// surface `transform=` field that references it. Safe on a transform
    /// nothing references yet; used on an already-referenced one, those
    /// references go dangling — [`Model::validate`] will report them.
    pub(crate) fn set_transform_id(&mut self, slot: u32, new_id: i64) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        let old_id = data::transform_id(&head).ok_or(EditError::WrongKind)?;
        let new_text = remap_name(card.token_text(head.name_tok), &|_| new_id)
            .ok_or(EditError::NoSuchField)?;
        self.cst
            .card_mut(slot)
            .unwrap()
            .set_token_text(head.name_tok, &new_text);
        if self.transform_index.get(&old_id) == Some(&slot) {
            self.transform_index.remove(&old_id);
        }
        self.transform_index.entry(new_id).or_insert(slot);
        Ok(())
    }

    /// Replace the values of a transform card. Same in-place vs. resplice
    /// strategy as [`Model::set_surface_coeffs`].
    pub(crate) fn set_transform_values(
        &mut self,
        slot: u32,
        values: &[f64],
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let head = data::head(card).ok_or(EditError::WrongKind)?;
        if data::transform_id(&head).is_none() {
            return Err(EditError::WrongKind);
        }
        let words: Vec<usize> = (head.values_start..card.tokens().len())
            .filter(|&i| !card.tokens()[i].is_trivia())
            .collect();
        let plain = words
            .iter()
            .all(|&k| crate::scan::float_at(card, k).is_some());
        if plain && words.len() == values.len() && !words.is_empty() {
            let strings: Vec<String> = values.iter().map(|v| fmt_num(*v)).collect();
            let edits: Vec<(usize, &str)> = words
                .iter()
                .zip(&strings)
                .map(|(&t, s)| (t, s.as_str()))
                .collect();
            self.cst.card_mut(slot).unwrap().rewrite_tokens(&edits);
            return Ok(());
        }
        let text = join_nums(values);
        match value_span(card, head.values_start) {
            Some((from, to)) => self.cst.card_mut(slot).unwrap().splice(from..to, &text),
            None => {
                let at = card.tokens()[head.name_tok].end() as usize;
                self.cst
                    .card_mut(slot)
                    .unwrap()
                    .splice(at..at, &format!(" {text}"));
            }
        }
        Ok(())
    }

    // --- title ---------------------------------------------------------------

    /// Where a synthesized title card belongs when none exists: position 0,
    /// or — if the model opens with a MESSAGE block — just after it. A
    /// MESSAGE block is zero-or-more `Message` cards (one per line unless
    /// continued, see segment.rs) followed by exactly one `Blank` card. A
    /// fixed-index guess ("Message ⇒ insert at 2") breaks on a multi-line
    /// message block.
    fn title_insert_pos(&self) -> usize {
        let mut i = 0;
        while self.cst.at(i).map(|c| c.kind()) == Some(CardKind::Message) {
            i += 1;
        }
        if i > 0 && self.cst.at(i).map(|c| c.kind()) == Some(CardKind::Blank) {
            i += 1;
        }
        i
    }

    /// Replace the model's title line, creating one if none exists. Title
    /// cards are lexically opaque (zero tokens — see lex.rs), so `splice`
    /// over the whole byte range is the only edit primitive that applies.
    pub fn set_title(&mut self, title: &str) {
        let text = self.terminate(title);
        let existing = self
            .cst
            .cards()
            .find(|c| c.kind() == CardKind::Title)
            .map(|c| c.slot());
        match existing {
            Some(slot) => {
                let len = self.cst.card(slot).unwrap().len_bytes();
                self.cst.card_mut(slot).unwrap().splice(0..len, &text);
            }
            None => {
                let at = self.title_insert_pos();
                self.cst.insert_at(at, Cst::new_card(CardKind::Title, text));
            }
        }
    }

    // --- in-card structural edits on a cell ---------------------------------

    /// Append a keyword parameter (`"imp:n=1"`, `"vol=3"`) to a cell, placing it
    /// after the last significant token and therefore before any trailing `$`
    /// comment. Whitespace and the comment are preserved.
    ///
    /// [`EditError::Invalid`] when the cell already has the parameter (an
    /// `IMP:` sharing a particle counts: MCNP rejects "more than one imp
    /// entries"), or when a data card gives it for every cell (MCNP rejects
    /// it given both ways).
    pub(crate) fn add_cell_param(&mut self, slot: u32, text: &str) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let text = text.trim();
        let key = param_key(text);
        if key.is_empty() {
            return Err(EditError::Invalid(format!(
                "`{text}` is not a cell parameter"
            )));
        }
        let (base, particles) = match key.split_once(':') {
            Some((b, p)) => (b, Some(p)),
            None => (key.as_str(), None),
        };
        let l = cell::layout(card);
        let clash = cell::params(card, &l.params).into_iter().find(|p| {
            p.key.eq_ignore_ascii_case(base)
                && match (&p.particle, particles) {
                    (Some(theirs), Some(ours)) => ours
                        .split(',')
                        .any(|q| crate::param::names_particle(theirs, q)),
                    _ => true,
                }
        });
        let cell =
            l.id.map_or("the cell".to_owned(), |id| format!("cell {id}"));
        if let Some(p) = clash {
            return Err(EditError::Invalid(format!(
                "{cell} already has `{}`: change it with set_param",
                p.qualified_key()
            )));
        }
        if let Some(name) = self.data_card_giving(&key) {
            return Err(EditError::Invalid(format!(
                "the `{name}` data card gives `{key}` for every cell, and MCNP rejects \
                 it on {cell} too"
            )));
        }
        let card = self.cst.card(slot).unwrap();
        let pos = last_significant_end(card).unwrap_or_else(|| content_end(card.text()));
        let insert = format!(" {text}");
        self.cst.card_mut(slot).unwrap().splice(pos..pos, &insert);
        Ok(())
    }

    /// Remove a cell's keyword parameter by qualified key. Returns `false` if the
    /// cell has no such parameter. Drops the keyword, its value, the blanks
    /// that separated it, and — for a starred parameter (`*fill=`, `*trcl=`) —
    /// the leading `*` too; a continuation line left empty goes as well.
    pub(crate) fn remove_cell_param(&mut self, slot: u32, key: &str) -> Result<bool, EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let params = cell::params(card, &l.params);
        let Some(p) = params
            .iter()
            .find(|p| p.qualified_key().eq_ignore_ascii_case(key))
        else {
            return Ok(false);
        };
        let range = removal_range(card.text(), param_span(card, p));
        self.cst.card_mut(slot).unwrap().splice(range, "");
        Ok(true)
    }

    /// Set a cell's keyword parameter wholesale, its key and star included,
    /// adding it if absent: `text` is the whole parameter (`*fill=2 (3)`).
    /// Used for `FILL` and `TRCL`, whose star belongs to the keyword.
    pub(crate) fn set_cell_keyword(
        &mut self,
        slot: u32,
        key: &str,
        text: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Cell {
            return Err(EditError::WrongKind);
        }
        let l = cell::layout(card);
        let params = cell::params(card, &l.params);
        match params.iter().find(|p| p.key.eq_ignore_ascii_case(key)) {
            Some(p) => {
                let range = param_span(card, p);
                self.cst.card_mut(slot).unwrap().splice(range, text);
            }
            None => {
                if let Some(name) = self.data_card_giving(key) {
                    return Err(EditError::Invalid(format!(
                        "the `{name}` data card gives `{key}` for every cell, and MCNP \
                         rejects it on a cell card too"
                    )));
                }
                let card = self.cst.card(slot).unwrap();
                let pos = last_significant_end(card).unwrap_or_else(|| content_end(card.text()));
                self.cst
                    .card_mut(slot)
                    .unwrap()
                    .splice(pos..pos, &format!(" {text}"));
            }
        }
        Ok(())
    }

    // --- data cards -----------------------------------------------------------

    /// Replace everything after a data card's name (and `:particle`) with
    /// `words`, separated by single spaces; no words removes the values. A
    /// trailing `$` comment is kept; comments and continuations among the old
    /// values go with them.
    pub(crate) fn set_data_words(&mut self, slot: u32, words: &[&str]) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Data {
            return Err(EditError::WrongKind);
        }
        let head = data::head(card).ok_or_else(|| {
            EditError::Invalid("the card has no name to keep its values after".into())
        })?;
        let text = words
            .iter()
            .map(|w| w.trim())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let target = match value_span(card, head.values_start) {
            Some((from, to)) if text.is_empty() => (removal_range(card.text(), from..to), text),
            Some((from, to)) => (from..to, text),
            None if text.is_empty() => return Ok(()),
            None => {
                let last = head.particle_tok.unwrap_or(head.name_tok);
                let at = card.tokens()[last].end() as usize;
                (at..at, format!(" {text}"))
            }
        };
        self.cst.card_mut(slot).unwrap().splice(target.0, &target.1);
        Ok(())
    }

    /// Set the values of keyword `name` on a keyword data card, `keywords`
    /// being the card's keyword set (as for [`crate::DataCard::keyword_entries`]):
    /// the values are replaced in place, or `name=value` is appended when the
    /// card does not have it.
    pub(crate) fn set_data_keyword(
        &mut self,
        slot: u32,
        name: &str,
        value: &str,
        keywords: &[&str],
    ) -> Result<(), EditError> {
        let from = self.keyword_values_start(slot)?;
        self.upsert_keyword(slot, from, keywords, name, value)
    }

    /// Remove keyword `name` and its values from a keyword data card; `false`
    /// if the card does not have it.
    pub(crate) fn remove_data_keyword(
        &mut self,
        slot: u32,
        name: &str,
        keywords: &[&str],
    ) -> Result<bool, EditError> {
        let from = self.keyword_values_start(slot)?;
        self.drop_keyword(slot, from, keywords, name)
    }

    fn keyword_values_start(&self, slot: u32) -> Result<usize, EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        if card.kind() != CardKind::Data {
            return Err(EditError::WrongKind);
        }
        data::head(card)
            .map(|h| h.values_start)
            .ok_or_else(|| EditError::Invalid("the card has no name".into()))
    }

    /// The `keyword [=] values` entries of a card from token `from` on, for
    /// an edit.
    fn entries_for_edit<'a>(
        card: &'a Card,
        from: usize,
        keywords: &[&str],
        name: &str,
    ) -> Result<Vec<crate::KeywordEntry<'a>>, EditError> {
        if !keywords.iter().any(|k| k.eq_ignore_ascii_case(name.trim())) {
            return Err(EditError::Invalid(format!(
                "`{}` is not one of the keywords given ({})",
                name.trim(),
                keywords.join(", ")
            )));
        }
        crate::values::keyword_entries(card, from, keywords).map_err(|e| {
            EditError::Invalid(format!("the card's keywords cannot be read: {}", e.message))
        })
    }

    fn upsert_keyword(
        &mut self,
        slot: u32,
        from: usize,
        keywords: &[&str],
        name: &str,
        value: &str,
    ) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let name = name.trim();
        let value = value.trim();
        let entries = Self::entries_for_edit(card, from, keywords, name)?;
        let toks = card.tokens();
        let (at, insert) = match entries.iter().find(|e| e.name.eq_ignore_ascii_case(name)) {
            Some(e) => {
                let words: Vec<usize> = e.values.word_tokens().collect();
                match (words.first(), words.last()) {
                    (Some(&first), Some(&last)) => (
                        toks[first].start as usize..toks[last].end() as usize,
                        value.to_owned(),
                    ),
                    _ => match sig(card, e.token + 1)
                        .filter(|&j| toks[j].kind == migjorn_syntax::SyntaxKind::Eq)
                    {
                        Some(eq) => {
                            let at = toks[eq].end() as usize;
                            (at..at, value.to_owned())
                        }
                        None => {
                            let at = toks[e.token].end() as usize;
                            (at..at, format!(" {value}"))
                        }
                    },
                }
            }
            None => {
                let at = last_significant_end(card).unwrap_or_else(|| content_end(card.text()));
                (at..at, format!(" {name}={value}"))
            }
        };
        self.cst.card_mut(slot).unwrap().splice(at, &insert);
        Ok(())
    }

    fn drop_keyword(
        &mut self,
        slot: u32,
        from: usize,
        keywords: &[&str],
        name: &str,
    ) -> Result<bool, EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let entries = Self::entries_for_edit(card, from, keywords, name)?;
        let Some(e) = entries
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name.trim()))
        else {
            return Ok(false);
        };
        let toks = card.tokens();
        let last = e
            .values
            .word_tokens()
            .last()
            .or_else(|| {
                sig(card, e.token + 1).filter(|&j| toks[j].kind == migjorn_syntax::SyntaxKind::Eq)
            })
            .unwrap_or(e.token);
        let range = removal_range(
            card.text(),
            toks[e.token].start as usize..toks[last].end() as usize,
        );
        self.cst.card_mut(slot).unwrap().splice(range, "");
        Ok(true)
    }

    /// Append an inline `$` comment to any card, before its line terminator. A
    /// `$` is prepended if the text does not already start with one.
    pub(crate) fn append_inline_comment(&mut self, slot: u32, text: &str) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let t = text.trim();
        let body = if t.starts_with('$') {
            t.to_owned()
        } else {
            format!("$ {t}")
        };
        let pos = content_end(card.text());
        self.cst
            .card_mut(slot)
            .unwrap()
            .splice(pos..pos, &format!(" {body}"));
        Ok(())
    }

    // --- structural edits (add / remove whole cards) ------------------------

    /// Give a snippet the file's line terminator, normalising any the caller
    /// supplied. An added card is a proper line, and — crucially — an add of a
    /// snippet followed by its removal restores the source byte-for-byte, because
    /// the inserted card and its terminator vanish together.
    fn terminate(&self, text: &str) -> String {
        let body = text
            .strip_suffix('\n')
            .map(|s| s.strip_suffix('\r').unwrap_or(s))
            .unwrap_or(text);
        let mut out = String::with_capacity(body.len() + 2);
        out.push_str(body);
        out.push_str(self.cst.eol().as_str());
        out
    }

    /// Lex `text` as one card of `kind` and insert it at file position `at`.
    /// Pure `Vec<u32>` insert — no other card is touched and nothing is re-lexed.
    fn insert_card(&mut self, kind: CardKind, at: usize, text: &str) -> u32 {
        let card = Cst::new_card(kind, self.terminate(text));
        self.cst.insert_at(at, card)
    }

    /// Position right after the title (and any leading `MESSAGE:` block) —
    /// where the cell block begins, empty or not.
    fn content_start_pos(&self) -> usize {
        let mut i = self.title_insert_pos();
        if self.cst.at(i).map(|c| c.kind()) == Some(CardKind::Title) {
            i += 1;
        }
        i
    }

    /// Where a new card of `kind` belongs when its block is currently empty —
    /// `end_of_block` can't find this, since it locates a block by its last
    /// existing card and an empty block has none.
    ///
    /// `remove_card` (like every removal in this module) only ever deletes
    /// the one card asked for — they never
    /// touch the `Blank` cards that delimit the cell/surface/data blocks, so
    /// those delimiters are still there even once a block's last card is
    /// gone. This walks past exactly the number of delimiters that precede
    /// `kind` (cell has none before it, surface has one — cell|surface — data
    /// has two — cell|surface and surface|data), landing right in the gap
    /// where that now-empty block's content used to live.
    fn empty_block_insert_pos(&self, kind: CardKind) -> Option<usize> {
        let blanks_before = match kind {
            CardKind::Cell => 0,
            CardKind::Surface => 1,
            CardKind::Data => 2,
            _ => return None,
        };
        let mut pos = self.content_start_pos();
        let mut seen = 0;
        while seen < blanks_before {
            if self.cst.at(pos)?.kind() == CardKind::Blank {
                seen += 1;
            }
            pos += 1;
        }
        Some(pos)
    }

    /// Index a freshly inserted (or rewritten) card of `kind`, so any way of
    /// adding a card indexes it the same way.
    fn index_new_card(&mut self, kind: CardKind, slot: u32) {
        match kind {
            CardKind::Cell => {
                if let Some(id) = self.cst.card(slot).map(cell::layout).and_then(|l| l.id) {
                    self.cell_index.entry(id).or_insert(slot);
                }
            }
            CardKind::Surface => {
                if let Some(id) = self.cst.card(slot).map(surface::layout).and_then(|l| l.id) {
                    self.surface_index.entry(id).or_insert(slot);
                }
            }
            CardKind::Data => {
                let head = self.cst.card(slot).and_then(data::head);
                if let Some(id) = head.as_ref().and_then(data::material_id) {
                    self.material_index.entry(id).or_insert(slot);
                } else if let Some(id) = head.as_ref().and_then(data::transform_id) {
                    self.transform_index.entry(id).or_insert(slot);
                }
            }
            _ => {}
        }
    }

    /// Lex `text` as one card of `kind`, add it at the end of its block and
    /// index it.
    pub(crate) fn add_card(&mut self, kind: CardKind, text: &str) -> Result<u32, EditError> {
        let at = self
            .cst
            .end_of_block(kind)
            .or_else(|| self.empty_block_insert_pos(kind))
            .ok_or(EditError::NoBlock)?;
        let slot = self.insert_card(kind, at, text);
        self.index_new_card(kind, slot);
        self.keep_if_readable(slot)?;
        Ok(slot)
    }

    /// Why the card at `slot`, just written by an edit, should not stay: a
    /// cell or surface that does not read in full (including a coefficient
    /// count MCNP rejects), or a material or transform that does not.
    fn written_card_problem(&self, slot: u32) -> Option<String> {
        let card = self.cst.card(slot)?;
        let readable = match card.kind() {
            CardKind::Cell => self.cell_at(slot).is_none_or(|c| c.well_formed()),
            CardKind::Surface => self.surface_at(slot).is_none_or(|s| s.well_formed()),
            CardKind::Data => match (self.material_at(slot), self.transform_at(slot)) {
                (Some(m), _) => m.well_formed(),
                (_, Some(t)) => t.well_formed(),
                _ => true,
            },
            _ => true,
        };
        if readable {
            return None;
        }
        let diagnostics = crate::model::card_diagnostics(card, slot);
        let message = diagnostics
            .iter()
            .find(|d| !d.message.ends_with("is not well formed"))
            .or(diagnostics.first())
            .map_or("the card cannot be read", |d| d.message.as_str());
        Some(format!("{message}: `{}`", card.text().trim()))
    }

    /// Take a just-inserted card out again when it cannot be read. Unlike
    /// [`Model::remove_card`], this leaves the per-cell data cards alone:
    /// the new card never had an entry in them.
    fn keep_if_readable(&mut self, slot: u32) -> Result<(), EditError> {
        match self.written_card_problem(slot) {
            None => Ok(()),
            Some(problem) => {
                self.unindex(slot);
                self.cst.remove_slot(slot);
                Err(EditError::Invalid(problem))
            }
        }
    }

    // --- inserting at an arbitrary position -----------------------------------

    /// Insert a new card of `kind` immediately after the card at `slot`,
    /// wherever in the document that is, and return its slot: a cell next to
    /// the one it was cloned from, a provenance comment after the title
    /// ([`Model::title_slot`]). An id it defines is indexed at once. Data
    /// cards holding one entry per cell or surface are left as they are, so
    /// a cell inserted before others shifts their entries; see
    /// [`Model::per_cell_cards`].
    ///
    /// `EditError::WrongKind` if `slot` does not resolve to a live card.
    pub fn insert_card_after(
        &mut self,
        slot: u32,
        kind: CardKind,
        text: &str,
    ) -> Result<u32, EditError> {
        let at = self.cst.position_of(slot).ok_or(EditError::WrongKind)?;
        let new_slot = self.insert_card(kind, at + 1, text);
        self.index_new_card(kind, new_slot);
        self.keep_if_readable(new_slot)?;
        Ok(new_slot)
    }

    /// Replace a content card's whole text, keeping its kind, and re-index the
    /// id it defines. [`EditError::Invalid`], changing nothing, when the new
    /// text does not read as a card of that kind (see `written_card_problem`).
    pub(crate) fn replace_card_text(&mut self, slot: u32, text: &str) -> Result<(), EditError> {
        let card = self.cst.card(slot).ok_or(EditError::WrongKind)?;
        let kind = card.kind();
        if !kind.is_content() {
            return Err(EditError::WrongKind);
        }
        let old = card.text().to_owned();
        let text = self.terminate(text);
        self.splice_whole(slot, kind, &text);
        if let Some(problem) = self.written_card_problem(slot) {
            self.splice_whole(slot, kind, &old);
            return Err(EditError::Invalid(problem));
        }
        Ok(())
    }

    fn splice_whole(&mut self, slot: u32, kind: CardKind, text: &str) {
        let len = self.cst.card(slot).unwrap().len_bytes();
        self.unindex(slot);
        self.cst.card_mut(slot).unwrap().splice(0..len, text);
        self.index_new_card(kind, slot);
    }

    /// Remove the card at `slot`, any kind, and drop the id it defines from
    /// the index. `false` if the slot was already removed. A cell's (or
    /// surface's) entry goes from every data card holding one per cell (per
    /// surface): `IMP:n`, `VOL`, `U`, `AREA`, a vertical-format row, ... — so
    /// the cells after it keep their own values. Other cards and their slots
    /// are untouched; a handle to the removed card fails cleanly.
    pub fn remove_card(&mut self, slot: u32) -> bool {
        if self.cst.card(slot).is_none() {
            return false;
        }
        self.drop_vector_entries(slot);
        self.unindex(slot);
        self.cst.remove_slot(slot)
    }

    /// Drop the index entry pointing at `slot`, if any (a duplicate id
    /// defined elsewhere keeps its own entry).
    fn unindex(&mut self, slot: u32) {
        let Some(card) = self.cst.card(slot) else {
            return;
        };
        let (index, id) = match card.kind() {
            CardKind::Cell => (&mut self.cell_index, cell::layout(card).id),
            CardKind::Surface => (&mut self.surface_index, surface::layout(card).id),
            CardKind::Data => {
                let head = data::head(card);
                if let Some(id) = head.as_ref().and_then(data::material_id) {
                    (&mut self.material_index, Some(id))
                } else {
                    (
                        &mut self.transform_index,
                        head.as_ref().and_then(data::transform_id),
                    )
                }
            }
            _ => return,
        };
        if let Some(id) = id {
            if index.get(&id) == Some(&slot) {
                index.remove(&id);
            }
        }
    }
}

/// Byte span of the values from token `from` to the last significant token:
/// what a rewrite of a whole value list replaces.
fn value_span(card: &Card, from: usize) -> Option<(usize, usize)> {
    let first = sig(card, from)?;
    let last = card.tokens().iter().rposition(|t| !t.is_trivia())?;
    (last >= first).then(|| {
        (
            card.tokens()[first].start as usize,
            card.tokens()[last].end() as usize,
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::{CardKind, Fill, Model, TransformSpec};

    fn slot_of_cell(m: &Model, id: i64) -> u32 {
        m.cell(id).unwrap().slot()
    }

    fn remove_cell(m: &mut Model, id: i64) -> bool {
        m.cell_mut(id).is_some_and(|c| c.remove())
    }

    fn remove_surface(m: &mut Model, id: i64) -> bool {
        m.surface_mut(id).is_some_and(|c| c.remove())
    }

    fn remove_material(m: &mut Model, id: i64) -> bool {
        m.material_mut(id).is_some_and(|c| c.remove())
    }

    fn remove_transform(m: &mut Model, id: i64) -> bool {
        m.transform_mut(id).is_some_and(|c| c.remove())
    }

    #[test]
    fn set_material_crosses_void_boundary_both_ways() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n2 0 1 imp:n=0\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 2);

        // void -> real: a density field appears, geometry and params intact.
        m.set_cell_material(s, 5).unwrap();
        assert_eq!(m.cell(2).unwrap().material(), Some(5));
        assert!(!m.cell(2).unwrap().is_void());
        assert!(m.to_source().contains("2 5 0 1 imp:n=0"));

        // real -> void: the density field is dropped again.
        m.set_cell_material(s, 0).unwrap();
        assert!(m.cell(2).unwrap().is_void());
        assert_eq!(m.cell(2).unwrap().density(), None);
        assert!(m.to_source().contains("2 0 1 imp:n=0"));
    }

    #[test]
    fn set_material_real_to_real_keeps_density() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_material(s, 7).unwrap();
        assert_eq!(m.cell(1).unwrap().material(), Some(7));
        assert_eq!(m.cell(1).unwrap().density(), Some(-1.0));
        assert!(m.to_source().contains("1 7 -1.0 -1 imp:n=1"));
    }

    #[test]
    fn set_density_replaces_only_the_density_field() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_density(s, -10.5).unwrap();
        assert_eq!(m.cell(1).unwrap().density(), Some(-10.5));
        assert!(m.to_source().contains("1 1 -10.5 -1 imp:n=1"));
        // void cell has no density to set
        let void = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let mut void = void;
        let vs = slot_of_cell(&void, 1);
        assert!(void.set_cell_density(vs, 1.0).is_err());
    }

    #[test]
    fn set_param_preserves_the_rest_of_the_card() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1 vol=3 $ keep\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.set_cell_param(s, "imp:n", "2"), Ok(()));
        let out = m.to_source();
        assert!(out.contains("imp:n=2"), "{out}");
        assert!(out.contains("vol=3"), "{out}");
        assert!(out.contains("$ keep"), "{out}");
        // an absent parameter is added, before the comment
        assert_eq!(m.set_cell_param(s, "tmp", "300"), Ok(()));
        assert!(m.to_source().contains("vol=3 tmp=300 $ keep"));
    }

    #[test]
    fn read_after_write_sees_the_write() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_material(s, 3).unwrap();
        // No flush/materialize: the very next read reflects the edit.
        assert_eq!(m.cell(1).unwrap().material(), Some(3));
    }

    #[test]
    fn set_surface_coeff_and_coeffs() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 RPP -1 1 -2 2 -3 3\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_coeff(s, 0, -5.0).unwrap();
        assert_eq!(m.surface(1).unwrap().coeffs().unwrap()[0], -5.0);
        assert!(m.to_source().contains("RPP -5 1 -2 2 -3 3"));

        // same-count replacement keeps the layout
        m.set_surface_coeffs(s, &[-1.0, 1.0, -2.0, 2.0, -3.0, 3.0])
            .unwrap();
        assert!(m.to_source().contains("RPP -1 1 -2 2 -3 3"));

        // a count MCNP rejects for the mnemonic changes nothing
        let before = m.to_source();
        let err = m.set_surface_coeffs(s, &[9.0]).unwrap_err();
        assert_eq!(err.to_string(), "RPP takes 6 coefficients, not 1");
        assert_eq!(m.to_source(), before);

        // a different count MCNP accepts reshapes the coefficient list
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 X 1 2\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_coeffs(s, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        assert_eq!(
            m.surface(1).unwrap().coeffs().unwrap(),
            vec![1.0, 2.0, 3.0, 4.0]
        );
    }

    #[test]
    fn set_surface_transform_set_insert_remove() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        // insert
        m.set_surface_transform(s, Some(4)).unwrap();
        assert_eq!(m.surface(1).unwrap().transform(), Some(4));
        assert!(m.to_source().contains("1 4 SO 5"));
        // replace
        m.set_surface_transform(s, Some(-4)).unwrap();
        assert_eq!(m.surface(1).unwrap().transform(), Some(-4));
        // remove
        m.set_surface_transform(s, None).unwrap();
        assert_eq!(m.surface(1).unwrap().transform(), None);
        assert!(m.to_source().contains("1 SO 5"));
    }

    #[test]
    fn set_surface_reflective_inserts_and_removes_the_star() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_reflective(s, true).unwrap();
        assert!(m.surface(1).unwrap().reflective());
        assert!(m.to_source().contains("*1 SO 5"));
        m.set_surface_reflective(s, false).unwrap();
        assert!(!m.surface(1).unwrap().reflective());
        assert!(m.to_source().contains("\n1 SO 5"));
    }

    #[test]
    fn set_surface_reflective_clears_a_white_marker() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n+1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_reflective(s, true).unwrap();
        assert!(m.surface(1).unwrap().reflective());
        assert!(!m.surface(1).unwrap().white());
        assert!(m.to_source().contains("*1 SO 5"));
    }

    #[test]
    fn set_surface_white_inserts_and_removes_the_prefix() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_white(s, true).unwrap();
        assert!(m.surface(1).unwrap().white());
        assert!(m.to_source().contains("+1 SO 5"));
        m.set_surface_white(s, false).unwrap();
        assert!(!m.surface(1).unwrap().white());
        assert!(m.to_source().contains("\n1 SO 5"));
    }

    #[test]
    fn set_surface_white_clears_a_reflective_marker() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n*1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_white(s, true).unwrap();
        assert!(m.surface(1).unwrap().white());
        assert!(!m.surface(1).unwrap().reflective());
        assert!(m.to_source().contains("+1 SO 5"));
    }

    #[test]
    fn set_material_entry_fields() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001.31c 1 8016 2\n");
        let s = m.material(1).unwrap().slot();
        m.set_material_fraction(s, 1, -0.5).unwrap();
        m.set_material_zaid(s, 0, "1002.31c").unwrap();
        let entries = m.material(1).unwrap().entries();
        assert_eq!(entries[0].0, "1002.31c");
        assert_eq!(entries[1].1, -0.5);
        assert!(m.to_source().contains("m1 1002.31c 1 8016 -0.5"));
    }

    #[test]
    fn set_transform_values_replaces_the_list() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\ntr1 0 0 5\n");
        let s = m.transform(1).unwrap().slot();
        m.set_transform_values(s, &[1.0, 2.0, 3.0]).unwrap();
        assert_eq!(
            m.transform(1).unwrap().values().numbers().unwrap(),
            vec![1.0, 2.0, 3.0]
        );
        assert!(m.to_source().contains("tr1 1 2 3"));
    }

    #[test]
    fn wrong_kind_is_rejected() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let surf = m.surface(1).unwrap().slot();
        assert_eq!(
            m.set_cell_material(surf, 2),
            Err(super::EditError::WrongKind)
        );
    }

    // --- id setters ----------------------------------------------------------

    #[test]
    fn set_cell_id_rewrites_the_token_and_the_index() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_id(s, 501).unwrap();
        assert!(m.cell(1).is_none());
        assert_eq!(m.cell(501).unwrap().slot(), s);
        assert!(m.to_source().contains("501 1 -1.0 -1 imp:n=1"));
    }

    #[test]
    fn set_cell_id_does_not_clobber_a_first_wins_duplicate() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let original = slot_of_cell(&m, 1);
        let dup = m.add_cell("1 0 -1 imp:n=1").unwrap().slot();
        assert_eq!(m.cell(1).unwrap().slot(), original); // first wins
        m.set_cell_id(dup, 501).unwrap();
        // the original's index entry for id 1 must be untouched
        assert_eq!(m.cell(1).unwrap().slot(), original);
        assert_eq!(m.cell(501).unwrap().slot(), dup);
    }

    #[test]
    fn set_cell_id_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let surf = m.surface(1).unwrap().slot();
        assert_eq!(m.set_cell_id(surf, 501), Err(super::EditError::WrongKind));
    }

    #[test]
    fn set_cell_id_supports_the_clone_workflow() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1 vol=3\n\n1 SO 5\n\nm1 1001 1\n");
        let source_text = m.cell(1).unwrap().text().to_owned();
        let clone_slot = m.add_cell(&source_text).unwrap().slot();
        m.set_cell_id(clone_slot, 501).unwrap();

        // the original is untouched
        assert!(m.cell(1).is_some());
        assert!(m.to_source().contains("1 1 -1.0 -1 imp:n=1 vol=3"));
        // the clone is independently addressable and editable
        assert_eq!(m.cell(501).unwrap().material(), Some(1));
        assert_eq!(m.cell(501).unwrap().density(), Some(-1.0));
        m.set_cell_geometry(clone_slot, "-2").unwrap();
        assert_eq!(m.cell(501).unwrap().signed_surfaces(), vec![-2]);
        assert_eq!(m.cell(1).unwrap().signed_surfaces(), vec![-1]); // original unaffected
    }

    #[test]
    fn set_cell_id_leaves_existing_references_dangling() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n2 0 1 #1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_id(s, 501).unwrap();
        // the complement still reads the old id — this is not a rename
        assert_eq!(m.cell(2).unwrap().cell_refs(), vec![1]);
        assert!(m.cell(1).is_none());
        assert!(!m.validate().is_empty());
    }

    #[test]
    fn set_surface_id_rewrites_the_token_and_the_index() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_id(s, 501).unwrap();
        assert!(m.surface(1).is_none());
        assert_eq!(m.surface(501).unwrap().slot(), s);
        assert!(m.to_source().contains("501 SO 5"));
    }

    #[test]
    fn set_surface_id_preserves_a_leading_white_prefix() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n+1 SO 5\n\nm1 1001 1\n");
        let s = m.surface(1).unwrap().slot();
        m.set_surface_id(s, 501).unwrap();
        assert!(m.surface(501).unwrap().white());
        assert!(m.to_source().contains("+501 SO 5"));
    }

    #[test]
    fn set_surface_id_does_not_clobber_a_first_wins_duplicate() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let original = m.surface(1).unwrap().slot();
        let dup = m.add_surface("1 PX 3").unwrap().slot();
        m.set_surface_id(dup, 501).unwrap();
        assert_eq!(m.surface(1).unwrap().slot(), original);
        assert_eq!(m.surface(501).unwrap().slot(), dup);
    }

    #[test]
    fn set_surface_id_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.set_surface_id(s, 501), Err(super::EditError::WrongKind));
    }

    #[test]
    fn set_material_id_rewrites_the_name_token_and_the_index() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nM1 1001 1\n");
        let s = m.material(1).unwrap().slot();
        m.set_material_id(s, 501).unwrap();
        assert!(m.material(1).is_none());
        assert_eq!(m.material(501).unwrap().slot(), s);
        // the mnemonic's original case is preserved
        assert!(m.to_source().contains("M501 1001 1"));
    }

    #[test]
    fn set_material_id_does_not_clobber_a_first_wins_duplicate() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let original = m.material(1).unwrap().slot();
        let dup = m.add_material("m1 8016 1").unwrap().slot();
        m.set_material_id(dup, 501).unwrap();
        assert_eq!(m.material(1).unwrap().slot(), original);
        assert_eq!(m.material(501).unwrap().slot(), dup);
    }

    #[test]
    fn set_material_id_leaves_a_referencing_cell_dangling() {
        let mut m = Model::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = m.material(1).unwrap().slot();
        m.set_material_id(s, 501).unwrap();
        // cell 1's material= field still reads the old id — this is not a rename
        assert_eq!(m.cell(1).unwrap().material(), Some(1));
        assert!(!m.validate().is_empty());
    }

    #[test]
    fn set_material_id_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.set_material_id(s, 501), Err(super::EditError::WrongKind));
    }

    #[test]
    fn set_transform_id_rewrites_the_name_token_and_the_index() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n*tr1 0 0 5\n");
        let s = m.transform(1).unwrap().slot();
        m.set_transform_id(s, 501).unwrap();
        assert!(m.transform(1).is_none());
        assert_eq!(m.transform(501).unwrap().slot(), s);
        // the leading `*` and the mnemonic's case are preserved
        assert!(m.to_source().contains("*tr501 0 0 5"));
    }

    #[test]
    fn set_transform_id_does_not_clobber_a_first_wins_duplicate() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\ntr1 0 0 5\n");
        let original = m.transform(1).unwrap().slot();
        let dup = m.add_transform("tr1 0 0 9").unwrap().slot();
        m.set_transform_id(dup, 501).unwrap();
        assert_eq!(m.transform(1).unwrap().slot(), original);
        assert_eq!(m.transform(501).unwrap().slot(), dup);
    }

    #[test]
    fn set_transform_id_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.set_transform_id(s, 501), Err(super::EditError::WrongKind));
    }

    // --- M3: structural edits ----------------------------------------------

    const SRC: &str = "t\n1 1 -1.0 -1 imp:n=1\n2 0 1 imp:n=0\n\n1 SO 5\n\nm1 1001 1\n";

    #[test]
    fn add_cell_appends_and_is_visible() {
        let mut m = Model::parse(SRC);
        let before = m.cells().count();
        m.add_cell("3 1 -1.0 -1 imp:n=1").unwrap();
        assert_eq!(m.cells().count(), before + 1);
        assert_eq!(m.cell(3).unwrap().id(), Some(3));
        assert!(m.to_source().contains("3 1 -1.0 -1 imp:n=1"));
        // it landed inside the cell block, before the blank delimiter
        assert!(m
            .to_source()
            .contains("2 0 1 imp:n=0\n3 1 -1.0 -1 imp:n=1\n\n1 SO 5"));
    }

    #[test]
    fn insert_card_after_places_a_clone_next_to_its_source() {
        use migjorn_syntax::CardKind;
        let mut m = Model::parse(
            "t\n1 1 -1.0 -1 imp:n=1\n2 0 1 imp:n=0\n3 0 1 imp:n=0\n\n1 SO 5\n\nm1 1001 1\n",
        );
        let source = m.cell(1).unwrap();
        let (anchor, text) = (source.slot(), source.text().to_owned());
        let clone = m.insert_card_after(anchor, CardKind::Cell, &text).unwrap();
        m.cell_mut_at(clone).unwrap().set_id(501).unwrap();
        // the clone sits between cell 1 and cell 2, not after cell 3
        assert!(
            m.to_source()
                .contains("1 1 -1.0 -1 imp:n=1\n501 1 -1.0 -1 imp:n=1\n2 0 1 imp:n=0"),
            "{}",
            m.to_source()
        );
        assert_eq!(m.cell(501).unwrap().slot(), clone);
    }

    #[test]
    fn insert_card_after_lands_right_after_the_anchor_slot() {
        use migjorn_syntax::CardKind;
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n2 0 1 imp:n=0\n\n1 SO 5\n\nm1 1001 1\n");
        let title_slot = m.title_slot().unwrap();
        m.insert_card_after(title_slot, CardKind::Comment, "c provenance banner")
            .unwrap();
        assert!(
            m.to_source()
                .starts_with("t\nc provenance banner\n1 0 -1 imp:n=1\n"),
            "{}",
            m.to_source()
        );
    }

    #[test]
    fn insert_card_after_indexes_a_cell_immediately() {
        use migjorn_syntax::CardKind;
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n3 0 1 imp:n=0\n\n1 SO 5\n\nm1 1001 1\n");
        let s1 = slot_of_cell(&m, 1);
        let new_slot = m
            .insert_card_after(s1, CardKind::Cell, "2 0 1 imp:n=0")
            .unwrap();
        assert_eq!(m.cell(2).unwrap().slot(), new_slot);
        assert!(
            m.to_source()
                .contains("1 0 -1 imp:n=1\n2 0 1 imp:n=0\n3 0 1 imp:n=0"),
            "{}",
            m.to_source()
        );
    }

    #[test]
    fn insert_card_after_missing_slot_is_rejected() {
        use migjorn_syntax::CardKind;
        let mut m = Model::parse(SRC);
        let removed_slot = slot_of_cell(&m, 1);
        assert!(remove_cell(&mut m, 1));
        assert_eq!(
            m.insert_card_after(removed_slot, CardKind::Comment, "c orphaned"),
            Err(super::EditError::WrongKind)
        );
    }

    #[test]
    fn remove_cell_by_id() {
        let mut m = Model::parse(SRC);
        assert!(remove_cell(&mut m, 2));
        assert!(m.cell(2).is_none());
        assert_eq!(m.cells().count(), 1);
        // an absent id is a no-op, reported as false
        assert!(!remove_cell(&mut m, 999));
    }

    #[test]
    fn add_then_remove_is_byte_identity() {
        let mut m = Model::parse(SRC);
        let src = m.to_source();
        m.add_cell("42 0 -1 imp:n=1").unwrap();
        assert!(remove_cell(&mut m, 42));
        assert_eq!(m.to_source(), src);
    }

    #[test]
    fn interleaved_edits_and_reads_stay_consistent() {
        let mut m = Model::parse(SRC);
        m.add_cell("3 0 -1 imp:n=1").unwrap();
        assert!(m.cell(3).unwrap().is_void());
        // read-modify-write across the model, then read again — no explicit flush
        let s = m.cell(3).unwrap().slot();
        m.set_cell_material(s, 1).unwrap();
        assert_eq!(m.cell(3).unwrap().material(), Some(1));
        assert!(remove_cell(&mut m, 3));
        assert!(m.cell(3).is_none());
    }

    #[test]
    fn removed_handle_fails_cleanly() {
        let mut m = Model::parse(SRC);
        let view = m.cell(2).unwrap();
        let slot = view.slot();
        assert!(remove_cell(&mut m, 2));
        // the tombstoned slot resolves to nothing, rather than a different card
        assert!(m.cst().card(slot).is_none());
    }

    #[test]
    fn add_surface_and_material_index_immediately() {
        let mut m = Model::parse(SRC);
        m.add_surface("2 PX 3").unwrap();
        assert_eq!(m.surface(2).unwrap().mnemonic(), Some("PX"));
        assert!(m.to_source().contains("1 SO 5\n2 PX 3\n\nm1 1001 1"));

        m.add_material("m2 8016 1").unwrap();
        assert_eq!(m.material(2).unwrap().id(), Some(2));
        assert!(m.to_source().contains("m2 8016 1"));
    }

    #[test]
    fn remove_surface_material_transform() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n2 PX 3\n\nm1 1001 1\ntr1 0 0 5\n");
        assert!(remove_surface(&mut m, 2));
        assert!(m.surface(2).is_none());
        assert!(remove_material(&mut m, 1));
        assert!(m.material(1).is_none());
        assert!(remove_transform(&mut m, 1));
        assert!(m.transform(1).is_none());
        assert!(!remove_transform(&mut m, 1)); // already gone
    }

    #[test]
    fn add_param_lands_before_a_trailing_comment() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 $ keep\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.add_cell_param(s, "vol=3").unwrap();
        assert!(
            m.to_source().contains("1 0 -1 imp:n=1 vol=3 $ keep"),
            "{}",
            m.to_source()
        );
        assert_eq!(m.cell(1).unwrap().param("vol").unwrap().value, "3");
    }

    #[test]
    fn add_param_to_a_void_cell_without_params() {
        let mut m = Model::parse("t\n2 0 1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 2);
        m.add_cell_param(s, "imp:n=1").unwrap();
        assert!(m.to_source().contains("2 0 1 imp:n=1"));
    }

    #[test]
    fn remove_param_drops_key_and_value() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 vol=3 $ keep\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.remove_cell_param(s, "vol"), Ok(true));
        let out = m.to_source();
        assert!(out.contains("1 0 -1 imp:n=1 $ keep"), "{out}");
        assert!(!out.contains("vol=3"), "{out}");
        assert_eq!(m.remove_cell_param(s, "nope"), Ok(false));
    }

    #[test]
    fn remove_starred_param_drops_the_star_too() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 *fill=1 (0 0 5)\n\n1 SO 10\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.remove_cell_param(s, "fill"), Ok(true));
        assert_eq!(m.cell_at(s).unwrap().text().trim_end(), "1 0 -1 imp:n=1");

        let mut m =
            Model::parse("t\n1 0 -1 imp:n=1 *trcl=(0 0 5 90 0 90)\n\n1 SO 10\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        assert_eq!(m.remove_cell_param(s, "trcl"), Ok(true));
        assert_eq!(m.cell_at(s).unwrap().text().trim_end(), "1 0 -1 imp:n=1");
    }

    #[test]
    fn set_fill_adds_when_absent() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 10\n\nm1 1001 1\n");
        m.cell_mut(1)
            .unwrap()
            .set_fill(Some(&Fill::universe(2)))
            .unwrap();
        assert_eq!(m.cell(1).unwrap().fill(), Ok(Some(Fill::universe(2))));
        assert!(m.to_source().contains("1 0 -1 imp:n=1 fill=2"));
    }

    #[test]
    fn set_fill_replaces_an_existing_one_star_and_all() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 fill=1\n\n1 SO 10\n\nm1 1001 1\n");

        // an inline transform in degrees writes `*fill`, moving the key
        let starred = Fill::Single {
            universe: 2,
            transform: Some(TransformSpec::Inline {
                values: vec![0.0, 0.0, 5.0, 90.0, 0.0, 90.0],
                degrees: true,
            }),
        };
        m.cell_mut(1).unwrap().set_fill(Some(&starred)).unwrap();
        assert_eq!(m.cell(1).unwrap().fill(), Ok(Some(starred)));
        assert!(m
            .to_source()
            .contains("1 0 -1 imp:n=1 *fill=2 (0 0 5 90 0 90)"));

        // and back to unstarred, replacing the whole thing again
        let plain = Fill::Single {
            universe: 3,
            transform: Some(TransformSpec::Number(30)),
        };
        m.cell_mut(1).unwrap().set_fill(Some(&plain)).unwrap();
        assert_eq!(m.cell(1).unwrap().fill(), Ok(Some(plain)));
        assert!(m.to_source().contains("1 0 -1 imp:n=1 fill=3 (30)"));
        assert!(!m.to_source().contains('*'));
    }

    #[test]
    fn set_fill_writes_a_lattice_array() {
        let mut m = Model::parse("t\n1 0 -1 lat=1 u=5\n\n1 SO 10\n\nm1 1001 1\n");
        let fill = Fill::Array {
            ranges: [(0, 1), (0, 0), (0, 0)],
            entries: vec![
                crate::FillEntry {
                    universe: 4,
                    transform: Some(TransformSpec::Number(2)),
                },
                crate::FillEntry {
                    universe: -7,
                    transform: None,
                },
            ],
        };
        m.cell_mut(1).unwrap().set_fill(Some(&fill)).unwrap();
        assert!(
            m.to_source().contains("fill=0:1 0:0 0:0 4 (2) -7"),
            "{}",
            m.to_source()
        );
        assert_eq!(m.cell(1).unwrap().fill(), Ok(Some(fill)));
    }

    #[test]
    fn set_fill_rejects_mixed_degrees() {
        let mut m = Model::parse("t\n1 0 -1 lat=1 u=5\n\n1 SO 10\n\nm1 1001 1\n");
        let inline = |degrees| {
            Some(TransformSpec::Inline {
                values: vec![1.0, 2.0, 3.0],
                degrees,
            })
        };
        let fill = Fill::Array {
            ranges: [(0, 1), (0, 0), (0, 0)],
            entries: vec![
                crate::FillEntry {
                    universe: 4,
                    transform: inline(true),
                },
                crate::FillEntry {
                    universe: 4,
                    transform: inline(false),
                },
            ],
        };
        let err = m.cell_mut(1).unwrap().set_fill(Some(&fill)).unwrap_err();
        assert!(matches!(err, super::EditError::Invalid(_)), "{err:?}");
    }

    #[test]
    fn set_fill_none_removes_it() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 *fill=2 (30)\n\n1 SO 10\n\nm1 1001 1\n");
        m.cell_mut(1).unwrap().set_fill(None).unwrap();
        assert_eq!(m.cell(1).unwrap().fill(), Ok(None));
        assert!(m.to_source().contains("1 0 -1 imp:n=1\n"));
    }

    #[test]
    fn set_trcl_writes_numbers_and_inline_transforms() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 10\n\nm1 1001 1\n");
        let inline = TransformSpec::Inline {
            values: vec![0.0, 0.0, 5.0, 30.0, 60.0, 90.0],
            degrees: true,
        };
        m.cell_mut(1).unwrap().set_trcl(Some(&inline)).unwrap();
        assert!(m
            .to_source()
            .contains("1 0 -1 imp:n=1 *trcl=(0 0 5 30 60 90)"));
        assert_eq!(m.cell(1).unwrap().trcl(), Ok(Some(inline)));
        m.cell_mut(1)
            .unwrap()
            .set_trcl(Some(&TransformSpec::Number(4)))
            .unwrap();
        assert!(m.to_source().contains("1 0 -1 imp:n=1 trcl=4\n"));
        m.cell_mut(1).unwrap().set_trcl(None).unwrap();
        assert!(m.to_source().contains("1 0 -1 imp:n=1\n"));
    }

    #[test]
    fn append_comment_goes_before_the_newline() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        m.cell_mut(1).unwrap().append_comment("added shim").unwrap();
        assert!(
            m.to_source().contains("1 0 -1 imp:n=1 $ added shim\n"),
            "{}",
            m.to_source()
        );
    }

    #[test]
    fn append_inline_comment_works_on_any_card_kind() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let surf = m.surface(1).unwrap().slot();
        m.append_inline_comment(surf, "added shim").unwrap();
        assert!(
            m.to_source().contains("1 SO 5 $ added shim\n"),
            "{}",
            m.to_source()
        );

        let mat = m.material(1).unwrap().slot();
        m.append_inline_comment(mat, "$ already prefixed").unwrap();
        assert!(
            m.to_source().contains("m1 1001 1 $ already prefixed\n"),
            "{}",
            m.to_source()
        );
    }

    #[test]
    fn editing_while_walking_the_cells_goes_through_slots() {
        let mut m =
            Model::parse("t\n1 0 -1 imp:n=1\n2 0 1 imp:n=1\n3 0 -2 imp:n=0\n\n1 SO 5\n\n2 SO 6\n");
        let slots: Vec<u32> = m.cells().map(|c| c.slot()).collect();
        for slot in slots {
            let mut cell = m.cell_mut_at(slot).unwrap();
            if cell.view().text().contains("imp:n=1") {
                cell.add_param("vol=2").unwrap();
            }
        }
        assert!(m.to_source().contains("1 0 -1 imp:n=1 vol=2\n"));
        assert!(m.to_source().contains("2 0 1 imp:n=1 vol=2\n"));
        assert!(!m.to_source().contains("3 0 -2 imp:n=0 vol=2\n"));
    }

    #[test]
    fn edit_error_has_a_readable_display() {
        assert_eq!(
            super::EditError::WrongKind.to_string(),
            "card is missing or is not the right kind for this edit"
        );
        assert_eq!(
            super::EditError::NoSuchField.to_string(),
            "the addressed field does not exist on this card"
        );
        assert_eq!(
            super::EditError::NoBlock.to_string(),
            "the model has no block of this kind to add the card into"
        );
        assert_eq!(super::EditError::Invalid("why".into()).to_string(), "why");
        let e: Box<dyn std::error::Error> = Box::new(super::EditError::NoBlock);
        assert!(e.to_string().contains("no block"));
    }

    #[test]
    fn add_normalises_a_trailing_newline() {
        let mut m = Model::parse(SRC);
        m.add_cell("7 0 -1 imp:n=1\n").unwrap();
        // exactly one terminator, no blank line introduced
        assert!(m.to_source().contains("7 0 -1 imp:n=1\n\n1 SO 5"));
        assert!(remove_cell(&mut m, 7));
        assert_eq!(m.to_source(), SRC);
    }

    // --- title ---------------------------------------------------------------

    #[test]
    fn title_reads_the_positional_title_card() {
        assert_eq!(Model::parse(SRC).title(), Some("t"));
    }

    #[test]
    fn title_is_none_when_absent() {
        assert_eq!(Model::parse("").title(), None);
    }

    #[test]
    fn title_after_leading_message_block() {
        let m =
            Model::parse("MESSAGE: outp=o\n\nMy Title\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        assert_eq!(m.title(), Some("My Title"));
    }

    #[test]
    fn set_title_replaces_existing() {
        let mut m = Model::parse(SRC);
        m.set_title("New Title");
        assert_eq!(m.title(), Some("New Title"));
        assert!(m.to_source().starts_with("New Title\n"));
    }

    #[test]
    fn set_title_creates_at_front_when_absent() {
        let mut m = Model::parse("");
        m.set_title("Fresh");
        assert_eq!(m.title(), Some("Fresh"));
        assert_eq!(m.to_source(), "Fresh\n");
    }

    #[test]
    fn set_title_inserts_after_leading_message_and_blank() {
        let mut m = Model::parse("MESSAGE: outp=o\n\n");
        m.set_title("New Title");
        assert_eq!(m.to_source(), "MESSAGE: outp=o\n\nNew Title\n");
    }

    // Regression for the naive "first card is Message -> fixed index 2" design
    // this rejects: an unmarked, multi-line MESSAGE block segments into one
    // Message card per line (segment.rs), not one card for the whole block.
    #[test]
    fn set_title_inserts_after_a_multiline_leading_message_block() {
        let mut m = Model::parse("MESSAGE: outp=o\nrun continues\n\n");
        m.set_title("New Title");
        assert_eq!(
            m.to_source(),
            "MESSAGE: outp=o\nrun continues\n\nNew Title\n"
        );
    }

    // --- add_transform ---------------------------------------------------------

    #[test]
    fn add_transform_is_indexed_immediately() {
        let mut m = Model::parse(SRC);
        m.add_transform("tr2 0 0 5").unwrap();
        assert_eq!(
            m.transform(2).unwrap().values().numbers().unwrap(),
            vec![0.0, 0.0, 5.0]
        );
        assert!(m.to_source().contains("tr2 0 0 5"));
    }

    #[test]
    fn add_transform_then_remove_is_byte_identity() {
        let mut m = Model::parse(SRC);
        let src = m.to_source();
        m.add_transform("tr9 0 0 1").unwrap();
        assert!(remove_transform(&mut m, 9));
        assert_eq!(m.to_source(), src);
    }

    // --- generic data cards ------------------------------------------------

    #[test]
    fn data_cards_is_a_superset_including_sdef() {
        let m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\nsdef pos=0 0 0\n");
        let names: Vec<Option<&str>> = m.data_cards().map(|d| d.name()).collect();
        assert_eq!(names, vec![Some("m1"), Some("sdef")]);
        let sdef = m.data_cards().find(|d| d.name() == Some("sdef")).unwrap();
        assert_eq!(sdef.particle(), None);
        assert!(!sdef.starred());
        assert!(sdef.text().starts_with("sdef pos=0 0 0"));
    }

    #[test]
    fn add_data_card_appends_a_generic_card() {
        let mut m = Model::parse(SRC);
        let slot = m.add_data_card("sdef pos=0 0 0").unwrap().slot();
        assert_eq!(m.data_card_at(slot).unwrap().name(), Some("sdef"));
        assert!(m.to_source().contains("sdef pos=0 0 0"));
    }

    #[test]
    fn add_data_card_after_removing_every_data_card() {
        let mut m = Model::parse(SRC);
        let slots: Vec<u32> = m.data_cards().map(|c| c.slot()).collect();
        for slot in slots {
            assert!(m.remove_card(slot));
        }
        let slot = m.add_data_card("sdef pos=0 0 0").unwrap().slot();
        assert_eq!(m.data_card_at(slot).unwrap().name(), Some("sdef"));
        assert!(m.to_source().ends_with("1 SO 5\n\nsdef pos=0 0 0\n"));
    }

    #[test]
    fn add_cell_after_removing_every_cell() {
        let mut m = Model::parse(SRC);
        assert!(remove_cell(&mut m, 1));
        assert!(remove_cell(&mut m, 2));
        let slot = m.add_cell("3 0 -1 imp:n=1").unwrap().slot();
        assert!(m.cell_at(slot).is_some());
        assert!(m.to_source().starts_with("t\n3 0 -1 imp:n=1\n\n1 SO 5"));
    }

    #[test]
    fn add_surface_after_removing_every_surface() {
        let mut m = Model::parse(SRC);
        assert!(remove_surface(&mut m, 1));
        let slot = m.add_surface("2 PX 3").unwrap().slot();
        assert!(m.surface_at(slot).is_some());
        assert!(m
            .to_source()
            .contains("2 0 1 imp:n=0\n\n2 PX 3\n\nm1 1001 1"));
    }

    #[test]
    fn add_data_card_then_remove_is_byte_identity() {
        let mut m = Model::parse(SRC);
        let src = m.to_source();
        let slot = m.add_data_card("mode n").unwrap().slot();
        assert!(m.remove_card(slot));
        assert_eq!(m.to_source(), src);
    }

    #[test]
    fn set_text_replaces_the_whole_card() {
        let mut m = Model::parse(SRC);
        let slot = m.add_data_card("sdef pos=0 0 0").unwrap().slot();
        m.data_card_mut_at(slot)
            .unwrap()
            .set_text("sdef pos=1 1 1")
            .unwrap();
        assert_eq!(m.data_card_at(slot).unwrap().text(), "sdef pos=1 1 1\n");
        assert!(m.to_source().contains("sdef pos=1 1 1"));
        assert!(!m.to_source().contains("sdef pos=0 0 0"));
    }

    #[test]
    fn set_text_reindexes_the_id() {
        let mut m = Model::parse(SRC);
        m.cell_mut(2).unwrap().set_text("7 0 1 imp:n=0").unwrap();
        assert!(m.cell(2).is_none());
        assert_eq!(m.cell(7).unwrap().material(), Some(0));
        m.material_mut(1).unwrap().set_text("m3 1001 1").unwrap();
        assert!(m.material(1).is_none());
        assert!(m.material(3).is_some());
        // text that is no longer a material leaves the material index
        let slot = m.material(3).unwrap().slot();
        m.data_card_mut_at(slot)
            .unwrap()
            .set_text("mode n")
            .unwrap();
        assert!(m.material(3).is_none());
        assert!(m.material_at(slot).is_none());
    }

    #[test]
    fn add_material_rejects_other_cards() {
        let mut m = Model::parse(SRC);
        let src = m.to_source();
        assert!(matches!(
            m.add_material("sdef pos=0 0 0"),
            Err(super::EditError::Invalid(_))
        ));
        assert!(matches!(
            m.add_transform("m5 1001 1"),
            Err(super::EditError::Invalid(_))
        ));
        assert_eq!(m.to_source(), src);
    }

    #[test]
    fn remove_data_card_by_slot() {
        let mut m = Model::parse(SRC);
        let slot = m.add_data_card("sdef pos=0 0 0").unwrap().slot();
        assert!(m.remove_card(slot));
        assert!(m.data_card_at(slot).is_none());
        assert!(!m.remove_card(slot)); // already gone
    }

    #[test]
    fn remove_data_card_cleans_up_material_index() {
        let mut m = Model::parse(SRC);
        let slot = m.add_material("m2 8016 1").unwrap().slot();
        assert!(m.material(2).is_some());
        assert!(m.remove_card(slot));
        assert!(m.material(2).is_none());
    }

    // --- geometry edits ------------------------------------------------------

    #[test]
    fn set_geometry_term_replaces_a_surface() {
        let mut m = Model::parse("t\n1 0 -1 2 -3 imp:n=1\n\n1 SO 5\n2 SO 6\n3 SO 7\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_geometry_term(s, 1, "-4").unwrap();
        assert_eq!(m.cell(1).unwrap().signed_surfaces(), vec![-1, -4, -3]);
        assert!(m.to_source().contains("1 0 -1 -4 -3 imp:n=1"));
    }

    #[test]
    fn set_geometry_term_replaces_a_whole_complement() {
        let mut m = Model::parse("t\n1 0 -1 #2\n2 0 1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_geometry_term(s, 1, "#3").unwrap();
        assert_eq!(m.cell(1).unwrap().cell_refs(), vec![3]);
        assert!(m.to_source().contains("1 0 -1 #3"));
    }

    #[test]
    fn set_geometry_term_rejects_out_of_range_position() {
        let mut m = Model::parse(SRC);
        let s = slot_of_cell(&m, 1);
        assert_eq!(
            m.set_geometry_term(s, 99, "5"),
            Err(super::EditError::NoSuchField)
        );
    }

    #[test]
    fn set_geometry_term_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let surf = m.surface(1).unwrap().slot();
        assert_eq!(
            m.set_geometry_term(surf, 0, "1"),
            Err(super::EditError::WrongKind)
        );
    }

    #[test]
    fn insert_geometry_term_wraps_and_hashes_a_cell() {
        let mut m = Model::parse(
            "t\n1 0 1 2 3 imp:n=1\n2 0 -1 imp:n=1\n\n1 SO 5\n2 SO 6\n3 SO 7\n\nm1 1001 1\n",
        );
        let s = slot_of_cell(&m, 1);
        let n = m.cell(1).unwrap().geometry().len();
        m.insert_geometry_term(s, 0, "(").unwrap();
        m.insert_geometry_term(s, n + 1, ")").unwrap();
        m.insert_geometry_term(s, n + 2, "#2").unwrap();
        let out = m.to_source();
        assert!(out.contains("1 0 ( 1 2 3 ) #2 imp:n=1"), "{out}");
        assert_eq!(m.cell(1).unwrap().cell_refs(), vec![2]);
    }

    #[test]
    fn insert_geometry_term_appends_a_union_when_position_equals_len() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n2 SO 6\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        let n = m.cell(1).unwrap().geometry().len();
        m.insert_geometry_term(s, n, ": 2").unwrap();
        assert_eq!(m.cell(1).unwrap().signed_surfaces(), vec![-1, 2]);
        assert!(m.to_source().contains("1 0 -1 : 2 imp:n=1"));
    }

    #[test]
    fn insert_geometry_term_into_an_empty_geometry() {
        let mut m = Model::parse("t\n2 0 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 2);
        assert_eq!(m.cell(2).unwrap().geometry().len(), 0);
        m.insert_geometry_term(s, 0, "-1").unwrap();
        assert_eq!(m.cell(2).unwrap().signed_surfaces(), vec![-1]);
        assert!(m.to_source().contains("2 0 -1 imp:n=1"));
    }

    #[test]
    fn insert_geometry_term_rejects_position_past_the_end() {
        let mut m = Model::parse(SRC);
        let s = slot_of_cell(&m, 1);
        let n = m.cell(1).unwrap().geometry().len();
        assert_eq!(
            m.insert_geometry_term(s, n + 1, "2"),
            Err(super::EditError::NoSuchField)
        );
    }

    #[test]
    fn insert_geometry_term_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let surf = m.surface(1).unwrap().slot();
        assert_eq!(
            m.insert_geometry_term(surf, 0, "("),
            Err(super::EditError::WrongKind)
        );
    }

    #[test]
    fn geometry_text_reads_the_exact_source() {
        let m = Model::parse("t\n1 0 -1  2   #3\n2 0 1 imp:n=1\n\n1 SO 5\n2 SO 6\n\nm1 1001 1\n");
        assert_eq!(m.cell(1).unwrap().geometry_text(), "-1  2   #3");
    }

    #[test]
    fn geometry_text_is_empty_for_an_empty_geometry() {
        let m = Model::parse("t\n2 0 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        assert_eq!(m.cell(2).unwrap().geometry_text(), "");
    }

    #[test]
    fn set_cell_geometry_replaces_the_whole_expression() {
        let mut m =
            Model::parse("t\n1 0 -1 imp:n=1 vol=3\n\n1 SO 5\n2 SO 6\n3 SO 7\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 1);
        m.set_cell_geometry(s, "(1 2) : 3").unwrap();
        assert_eq!(m.cell(1).unwrap().geometry_text(), "(1 2) : 3");
        assert_eq!(m.cell(1).unwrap().signed_surfaces(), vec![1, 2, 3]);
        let out = m.to_source();
        assert!(out.contains("1 0 (1 2) : 3 imp:n=1 vol=3"), "{out}");
    }

    #[test]
    fn set_cell_geometry_unites_two_cells() {
        let mut m = Model::parse(
            "t\n1 0 -1 -2 imp:n=1\n2 0 -3 imp:n=1\n3 0 1 imp:n=1\n\n1 SO 5\n2 SO 6\n3 SO 7\n\nm1 1001 1\n",
        );
        let a = m.cell(1).unwrap().geometry_text();
        let b = m.cell(2).unwrap().geometry_text();
        let s = slot_of_cell(&m, 3);
        m.set_cell_geometry(s, &format!("({a}) : ({b})")).unwrap();
        assert_eq!(m.cell(3).unwrap().geometry_text(), "(-1 -2) : (-3)");
        assert_eq!(m.cell(3).unwrap().signed_surfaces(), vec![-1, -2, -3]);
    }

    #[test]
    fn set_cell_geometry_fills_in_an_empty_geometry() {
        let mut m = Model::parse("t\n2 0 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
        let s = slot_of_cell(&m, 2);
        m.set_cell_geometry(s, "-1").unwrap();
        assert_eq!(m.cell(2).unwrap().signed_surfaces(), vec![-1]);
        assert!(m.to_source().contains("2 0 -1 imp:n=1"));
    }

    #[test]
    fn set_cell_geometry_wrong_kind_is_rejected() {
        let mut m = Model::parse(SRC);
        let surf = m.surface(1).unwrap().slot();
        assert_eq!(
            m.set_cell_geometry(surf, "-1"),
            Err(super::EditError::WrongKind)
        );
    }

    #[test]
    fn remove_data_card_respects_duplicate_id_first_wins() {
        let mut m = Model::parse(SRC);
        let first = m.material(1).unwrap().slot();
        let dup = m.add_material("m1 8016 1").unwrap().slot();
        assert_ne!(first, dup);
        // the index still points at the first-wins slot
        assert_eq!(m.material(1).unwrap().slot(), first);
        assert!(m.remove_card(dup));
        // removing the unindexed duplicate must not touch the live entry
        assert_eq!(m.material(1).unwrap().slot(), first);
    }

    // --- cell parameters --------------------------------------------------

    #[test]
    fn add_param_rejects_a_parameter_the_cell_already_has() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 vol=2\n\n1 SO 5\n\n");
        let mut c = m.cell_mut(1).unwrap();
        let err = c.add_param("imp:n=3").unwrap_err();
        assert_eq!(
            err.to_string(),
            "cell 1 already has `imp:n`: change it with set_param"
        );
        // a particle list sharing a particle clashes too (MCNP: "more than one imp")
        assert!(c.add_param("imp:n,p=1").is_err());
        assert!(c.add_param("VOL=1").is_err());
        // another particle does not
        c.add_param("imp:p=1").unwrap();
        assert!(m.to_source().contains("1 0 -1 imp:n=1 vol=2 imp:p=1\n"));
    }

    #[test]
    fn a_parameter_a_data_card_gives_is_not_added_to_a_cell() {
        let src = "t\n1 0 -1\n2 0 1\n\n1 SO 5\n\nimp:n 1 0\nu 0 0\n";
        let mut m = Model::parse(src);
        let mut c = m.cell_mut(1).unwrap();
        let err = c.set_importance("n", Some(2.0)).unwrap_err();
        assert!(
            err.to_string()
                .contains("the `imp:n` data card gives `imp:n`"),
            "{err}"
        );
        assert!(c.set_universe(Some(3)).is_err());
        // a particle the data card does not name is fine
        c.set_importance("p", Some(1.0)).unwrap();
        assert!(m.to_source().contains("1 0 -1 imp:p=1\n"));
    }

    #[test]
    fn vertical_format_columns_count_as_data_cards() {
        let src = "t\n1 0 -1\n2 0 1\n\n1 SO 5\n\n#  imp:n  u\n   1      0\n   0      0\n";
        let mut m = Model::parse(src);
        let err = m.cell_mut(1).unwrap().set_universe(Some(2)).unwrap_err();
        assert!(err.to_string().contains("the `#` data card"), "{err}");
    }

    #[test]
    fn set_param_adds_a_missing_parameter() {
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 $ c\n\n1 SO 5\n\n");
        let mut c = m.cell_mut(1).unwrap();
        c.set_param("vol", "3").unwrap();
        c.set_param("vol", "4").unwrap();
        assert!(m.to_source().contains("1 0 -1 imp:n=1 vol=4 $ c\n"));
    }

    #[test]
    fn importance_universe_and_lattice_setters() {
        let mut m = Model::parse("t\n1 0 -1 imp:n,p=1\n2 0 1 imp:n=1\n\n1 SO 5\n\n");
        let mut c = m.cell_mut(2).unwrap();
        c.set_importance("N", Some(0.5)).unwrap();
        c.set_universe(Some(-4)).unwrap();
        c.set_lattice(Some(1)).unwrap();
        assert!(c.set_lattice(Some(3)).is_err());
        assert_eq!(c.view().importance("n"), Ok(Some(0.5)));
        assert_eq!(c.view().universe(), Ok(Some(-4)));
        assert_eq!(c.view().lattice(), Ok(Some(1)));
        c.set_importance("n", None).unwrap();
        c.set_universe(None).unwrap();
        c.set_lattice(None).unwrap();
        assert_eq!(c.view().text(), "2 0 1\n");
        // a shared IMP is not split
        let err = m
            .cell_mut(1)
            .unwrap()
            .set_importance("n", Some(2.0))
            .unwrap_err();
        assert!(
            err.to_string().contains("`imp:n,p` sets several particles"),
            "{err}"
        );
    }

    #[test]
    fn removing_the_only_parameter_on_a_continuation_line_drops_the_line() {
        // A line of blanks would end the cell block for MCNP.
        let mut m = Model::parse("t\n1 0 -1 imp:n=1\n     vol=2\n2 0 1 imp:n=0\n\n1 SO 5\n\n");
        assert!(m.cell_mut(1).unwrap().remove_param("vol").unwrap());
        assert_eq!(m.cell(1).unwrap().text(), "1 0 -1 imp:n=1\n");
        // the same with a `&` continuation: the `&` goes too
        let mut m = Model::parse("t\n1 0 -1 imp:n=1 &\n     vol=2\n2 0 1 imp:n=0\n\n1 SO 5\n\n");
        assert!(m.cell_mut(1).unwrap().remove_param("vol").unwrap());
        assert_eq!(m.cell(1).unwrap().text(), "1 0 -1 imp:n=1\n");
        // a parameter leading a continuation line keeps the indentation
        let mut m = Model::parse("t\n1 0 -1\n     vol=2 imp:n=1\n\n1 SO 5\n\n");
        assert!(m.cell_mut(1).unwrap().remove_param("vol").unwrap());
        assert_eq!(m.cell(1).unwrap().text(), "1 0 -1\n     imp:n=1\n");
    }

    #[test]
    fn density_on_a_void_cell_says_why() {
        let mut m = Model::parse("t\n3 0 -1 imp:n=1\n\n1 SO 5\n\n");
        let err = m.cell_mut(3).unwrap().set_density(-1.0).unwrap_err();
        assert_eq!(
            err.to_string(),
            "cell 3 is void, so it has no density: set its material first"
        );
    }

    // --- data cards -------------------------------------------------------

    #[test]
    fn data_card_lookup_by_name() {
        let m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nimp:n 1\n*f4:p 1\nNPS 10\n");
        assert_eq!(m.data_card("nps").unwrap().values().text(), "10");
        assert_eq!(m.data_card("F4").unwrap().particle(), Some("p"));
        assert!(m.data_card("f4:n").is_none());
        assert!(m.data_card("*f4:P").is_some());
        assert!(m.data_card("imp:n").is_some());
        assert!(m.data_card("sdef").is_none());
    }

    #[test]
    fn set_words_replaces_the_values_and_keeps_the_trailing_comment() {
        let src = "t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nf4:n 1 $ bins\ne4 1 2\n     3 4\nprint\n";
        let mut m = Model::parse(src);
        let slot = |m: &Model, n: &str| m.data_card(n).unwrap().slot();
        let s = slot(&m, "f4");
        m.data_card_mut_at(s)
            .unwrap()
            .set_words(&["1", "2"])
            .unwrap();
        let s = slot(&m, "e4");
        m.data_card_mut_at(s)
            .unwrap()
            .set_words(&["0.1", "1", "20"])
            .unwrap();
        let s = slot(&m, "print");
        m.data_card_mut_at(s).unwrap().set_words(&["110"]).unwrap();
        assert!(
            m.to_source()
                .ends_with("f4:n 1 2 $ bins\ne4 0.1 1 20\nprint 110\n"),
            "{}",
            m.to_source()
        );
        let s = slot(&m, "print");
        m.data_card_mut_at(s).unwrap().set_words(&[]).unwrap();
        assert!(m.to_source().ends_with("\nprint\n"));
    }

    #[test]
    fn keyword_edits_on_a_keyword_card() {
        const KEYS: [&str; 6] = ["geom", "origin", "imesh", "iints", "jmesh", "out"];
        let src = "t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nfmesh4:n geom=xyz origin 0 0 0 $ mesh\n     imesh 10 iints 5\n";
        let mut m = Model::parse(src);
        let s = m.data_card("fmesh4").unwrap().slot();
        let mut card = m.data_card_mut_at(s).unwrap();
        card.set_keyword("imesh", "20 30", &KEYS).unwrap();
        card.set_keyword("GEOM", "cyl", &KEYS).unwrap();
        card.set_keyword("out", "ij", &KEYS).unwrap();
        assert!(card.remove_keyword("iints", &KEYS).unwrap());
        assert!(!card.remove_keyword("jmesh", &KEYS).unwrap());
        assert!(card.set_keyword("nope", "1", &KEYS).is_err());
        assert_eq!(
            card.view().text(),
            "fmesh4:n geom=cyl origin 0 0 0 $ mesh\n     imesh 20 30 out=ij\n"
        );
    }

    // --- materials ----------------------------------------------------------

    #[test]
    fn material_entries_and_keywords() {
        let src = "t\n1 1 -1 -1 imp:n=1\n\n1 SO 5\n\nm1 1001.80c 2\n     8016.80c 1 nlib=80c\n";
        let mut m = Model::parse(src);
        let mut mat = m.material_mut(1).unwrap();
        mat.add_entry("6000.80c", 0.5).unwrap();
        assert!(mat.add_entry("carbon", 1.0).is_err());
        assert_eq!(mat.view().entry_index("8016"), Some(1));
        assert_eq!(mat.view().entry_index("6000.80C"), Some(2));
        assert_eq!(mat.view().entry_index("1001.70c"), None);
        mat.set_keyword("nlib", "00c").unwrap();
        mat.set_keyword("gas", "1").unwrap();
        assert!(mat.set_keyword("colour", "red").is_err());
        assert_eq!(
            mat.view().text(),
            "m1 1001.80c 2\n     8016.80c 1 6000.80c 0.5 nlib=00c gas=1\n"
        );
        assert!(mat.remove_keyword("NLIB").unwrap());
        mat.remove_entry(0).unwrap();
        assert!(mat.remove_entry(5).is_err());
        assert_eq!(
            mat.view().text(),
            "m1\n     8016.80c 1 6000.80c 0.5 gas=1\n"
        );
        assert!(mat.view().well_formed());
    }

    #[test]
    fn an_entry_lands_before_the_keywords_of_a_material_without_entries() {
        let mut m = Model::parse("t\n1 1 -1 -1 imp:n=1\n\n1 SO 5\n\nm1 nlib=80c\n");
        m.material_mut(1).unwrap().add_entry("1001", 1.0).unwrap();
        assert_eq!(m.material(1).unwrap().text(), "m1 1001 1 nlib=80c\n");
    }

    // --- refusing unreadable cards ------------------------------------------

    #[test]
    fn unreadable_cards_are_not_added() {
        let src = "t\n1 0 -1\n2 0 1\n\n1 SO 5\n\nimp:n 1 0\n";
        let mut m = Model::parse(src);
        assert!(m.add_cell("garbage").is_err());
        assert!(m.add_surface("2 SO 1 2").is_err());
        let err = m.add_surface("2 BOX 0 0 0 1 0 0 0 1 0 0").unwrap_err();
        assert!(
            err.to_string()
                .contains("BOX takes 9 or 12 coefficients, not 10"),
            "{err}"
        );
        assert!(m.add_material("m2 1001").is_err());
        assert!(m.add_transform("tr2 0 0 0 1").is_err());
        let anchor = m.cell(1).unwrap().slot();
        assert!(m
            .insert_card_after(anchor, CardKind::Cell, "x y z")
            .is_err());
        // nothing changed: not even the IMP:N entries
        assert_eq!(m.to_source(), src);
    }

    #[test]
    fn set_text_keeps_the_card_when_the_new_text_is_unreadable() {
        let src = "t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n";
        let mut m = Model::parse(src);
        assert!(m.surface_mut(1).unwrap().set_text("1 SO").is_err());
        assert!(m.cell_mut(1).unwrap().set_text("one 0 -1").is_err());
        assert_eq!(m.to_source(), src);
        assert_eq!(
            m.surface(1).unwrap().slot(),
            m.surfaces().next().unwrap().slot()
        );
        m.surface_mut(1).unwrap().set_text("1 SO 6").unwrap();
        assert_eq!(m.surface(1).unwrap().coeffs().unwrap(), vec![6.0]);
    }

    #[test]
    fn a_coefficient_count_mcnp_rejects_is_a_diagnostic() {
        let m = Model::parse("t\n1 0 -1 imp:n=1\n\n1 SO 5 6\n2 P 1 2 3 4 5\n3 X 1 2 3\n\n");
        assert!(!m.surface(1).unwrap().well_formed());
        assert!(m.surface(2).unwrap().well_formed());
        let d = m.surface(3).unwrap().diagnostics();
        assert!(
            d.iter()
                .any(|d| d.message == "surface 3: X takes 2, 4 or 6 coefficients, not 3"),
            "{d:?}"
        );
        // the coefficients still read
        assert_eq!(m.surface(1).unwrap().coeffs().unwrap(), vec![5.0, 6.0]);
    }
}
