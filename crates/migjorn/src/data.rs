//! Typed projection of data cards: `Mn`, `TRn` / `*TRn`, and the generic
//! pass-through for everything else.

use migjorn_syntax::{Card, SyntaxKind};
use std::ops::Range;

use crate::scan::{float_at, kind_at, next, sig, split_name, text_at};

/// The head of any data card: an optional `*`, a mnemonic, an optional trailing
/// id baked into the mnemonic token, and an optional `:particle`.
#[derive(Debug, Clone)]
pub(crate) struct DataHead {
    pub starred: bool,
    /// Alphabetic part, lowercased (`m`, `mt`, `tr`, `f`, `sdef`).
    pub mnemonic: String,
    /// Trailing digits of the name token (`m1` -> 1, `sdef` -> None).
    pub number: Option<i64>,
    /// Token of the `:particle` designator.
    pub particle_tok: Option<usize>,
    pub name_tok: usize,
    /// Token index of the first value.
    pub values_start: usize,
}

pub(crate) fn head(card: &Card) -> Option<DataHead> {
    let mut i = sig(card, 0)?;
    let starred = kind_at(card, i) == Some(SyntaxKind::Star);
    if starred {
        i = next(card, i)?;
    }
    if kind_at(card, i) != Some(SyntaxKind::Ident) {
        return None;
    }
    let name = text_at(card, i)?;
    let (alpha, number) = split_name(name);
    let name_tok = i;

    let mut cursor = next(card, i);
    let mut particle_tok = None;
    if cursor.is_some_and(|j| kind_at(card, j) == Some(SyntaxKind::Colon)) {
        let after = next(card, cursor.unwrap());
        if after.is_some_and(|j| kind_at(card, j) == Some(SyntaxKind::Ident)) {
            particle_tok = after;
            cursor = next(card, after.unwrap());
        } else {
            cursor = after;
        }
    }

    Some(DataHead {
        starred,
        mnemonic: alpha.to_ascii_lowercase(),
        number,
        particle_tok,
        name_tok,
        values_start: cursor.unwrap_or(card.tokens().len()),
    })
}

/// Is this an `Mn` material card? `mt1` / `mx1` / `mode` deliberately are not —
/// they reference a material or are unrelated, they do not define one.
pub(crate) fn material_id(head: &DataHead) -> Option<i64> {
    (head.mnemonic == "m").then_some(head.number).flatten()
}

/// Is this a `TRn` / `*TRn` transform card?
pub(crate) fn transform_id(head: &DataHead) -> Option<i64> {
    (head.mnemonic == "tr").then_some(head.number).flatten()
}

/// Keywords an `Mn` card may carry after its `zaid fraction` pairs (MCNP 6.2
/// and 6.3).
pub(crate) const MATERIAL_KEYWORDS: [&str; 16] = [
    "gas", "estep", "hstep", "nlib", "plib", "pnlib", "elib", "hlib", "alib", "slib", "tlib",
    "dlib", "cond", "refi", "refc", "refs",
];

/// Token index of a material card's first keyword (`nlib=`, `gas`, ...), or
/// the card's end. ZAIDs and fractions are numbers, so the first identifier
/// ends the entries.
pub(crate) fn material_keywords_start(card: &Card, head: &DataHead) -> usize {
    let end = card.tokens().len();
    let mut i = head.values_start;
    while let Some(k) = sig(card, i) {
        if kind_at(card, k) == Some(SyntaxKind::Ident) {
            return k;
        }
        i = k + 1;
    }
    end
}

/// Material entries as `(zaid, fraction)` pairs, up to the first keyword.
///
/// The ZAID keeps its library suffix (`1001.31c`) verbatim. A positive fraction
/// is atomic, a negative one is by weight; both are returned as written.
pub(crate) fn material_entries<'a>(card: &'a Card, head: &DataHead) -> (Vec<(&'a str, f64)>, bool) {
    let tokens = material_entry_tokens(card, head);
    let entries = tokens
        .iter()
        .map(|&(z, f)| (card.token_text(z), float_at(card, f).expect("checked")))
        .collect();
    let read_to = tokens.last().map_or(head.values_start, |&(_, f)| f + 1);
    let well_formed = sig(card, read_to).is_none_or(|k| k == material_keywords_start(card, head))
        && crate::values::keyword_entries(
            card,
            material_keywords_start(card, head),
            &MATERIAL_KEYWORDS,
        )
        .is_ok();
    (entries, well_formed)
}

/// Token indices of each material entry as `(zaid_tok, frac_tok)` pairs, in file
/// order, up to the first keyword. This is the edit-side companion to
/// [`material_entries`]: the reader wants the parsed values, an edit wants the
/// token to rewrite. Stops at the first entry it cannot read a fraction for,
/// exactly as the reader does, so the two always agree on which entries exist.
pub(crate) fn material_entry_tokens(card: &Card, head: &DataHead) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let end = material_keywords_start(card, head);
    let mut i = head.values_start;

    while i < end {
        let Some(zaid_tok) = sig(card, i).filter(|&k| k < end) else {
            break;
        };
        if kind_at(card, zaid_tok) != Some(SyntaxKind::Number) {
            break;
        }
        let Some(frac_tok) = next(card, zaid_tok).filter(|&k| k < end) else {
            break;
        };
        if float_at(card, frac_tok).is_none() {
            break;
        }
        out.push((zaid_tok, frac_tok));
        i = frac_tok + 1;
    }

    out
}

/// Why a `TRn` card's values cannot be read: a value that is not a number or
/// a shortcut, or a transform MCNP would not build (a count it does not
/// accept, a degenerate rotation, an `m` other than 1 or -1).
pub(crate) fn transform_problem(card: &Card, head: &DataHead) -> Option<(Range<usize>, String)> {
    transform_affine(card, head).err()
}

/// The transform a `TRn` card defines, or why it cannot be read: as a token
/// range and a message.
pub(crate) fn transform_affine(
    card: &Card,
    head: &DataHead,
) -> Result<crate::Affine, (Range<usize>, String)> {
    let values = crate::values::Values::new(card, head.values_start, card.tokens().len());
    let expanded = values
        .expand()
        .map_err(|e| (crate::surface::token_range(card, &e.span), e.message))?;
    crate::Affine::from_values(&expanded, head.starred)
        .map_err(|message| (head.name_tok..card.tokens().len(), message))
}
