//! What data cards say about cells, surfaces, materials, transforms,
//! universes and tallies: one declarative table that renumber and validate
//! both read, so the two cannot disagree about which values are ids.
//!
//! Each [`Spec`] names a card by its mnemonic and says what its trailing
//! number is (a material it defines, a tally it belongs to, ...), how its
//! values carry ids ([`Shape`]) and whether it holds one entry per cell or
//! surface ([`Vector`]). The few cards whose ids depend on another card (an
//! `SI` holds cells because `SDEF CEL=` names it; an `FU` holds cells because
//! its `FT` has `ICD`; a vertical-format row because of its `#` header) are
//! resolved through a [`Context`] built once per model.
//!
//! Shortcuts among ids: `nR` and `nJ` repeat or skip an id and need nothing;
//! `nI` interpolates ids, which [`CardRefs::runs`] exposes so a renumber can
//! keep or expand it; `xM` and `nLOG` make ids no renumber can follow, so they
//! are reported in [`CardRefs::unfollowed`] rather than silently left alone.
//! Every reference listed here was checked against MCNP 6.2: an undefined id
//! in it is fatal, or (`FMESH TR=`) silently changes the result.

use migjorn_syntax::{Card, CardKind, Cst, SyntaxKind};
use rustc_hash::{FxHashMap, FxHashSet};
use std::ops::Range;

use crate::compose::IdKind;
use crate::data::{self, DataHead};
use crate::scan::{kind_at, parse_int, prev, sig, split_name};
use crate::values::{keyword_entries, Shortcut};

/// What an id on a data card does with the thing it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Names something defined elsewhere: dangling if that is undefined.
    Ref,
    /// Defines it (`Mn`, `TRn`, `Fn`, the `U` data card).
    Def,
    /// Carries the number without defining or needing it (`FCn`, `En`):
    /// moved by a renumber, never checked.
    Tag,
}

/// One id on a data card.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ref {
    pub tok: usize,
    pub kind: IdKind,
    pub role: Role,
    /// The id is the trailing number of the card's name (`m1`, `f4`).
    pub in_name: bool,
}

/// A token range whose numbers are all ids of one kind: an `nI` in it
/// interpolates ids. `skip_parens` excludes parenthesised groups.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub kind: IdKind,
    pub range: Range<usize>,
    pub skip_parens: bool,
}

/// Ids a card holds that cannot be read with certainty, and why.
#[derive(Debug, Clone)]
pub(crate) struct Unread {
    pub kind: IdKind,
    pub range: Range<usize>,
    pub reason: String,
}

#[derive(Debug, Default)]
pub(crate) struct CardRefs {
    pub refs: Vec<Ref>,
    pub runs: Vec<Run>,
    pub unfollowed: Vec<Unread>,
}

impl CardRefs {
    fn push(&mut self, tok: usize, kind: IdKind, role: Role) {
        self.refs.push(Ref {
            tok,
            kind,
            role,
            in_name: false,
        });
    }

    fn unread(&mut self, kind: IdKind, range: Range<usize>, reason: String) {
        self.unfollowed.push(Unread {
            kind,
            range,
            reason,
        });
    }
}

/// One entry per cell, or per surface, in input order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Vector {
    Cell,
    Surface,
}

/// How a card's values carry ids.
#[derive(Clone, Copy)]
enum Shape {
    /// No ids among the values.
    None,
    /// Every number is an id (`CF`, `SF`, `FS`, `TALNP`).
    List(IdKind),
    /// Numbers outside parentheses are ids of the kind; a parenthesised
    /// single number is a transform (`U`, `FILL`, `TRCL` data cards).
    PerCell(IdKind, Role),
    /// The leading values, one kind each (`WWG`: tally, then cell).
    Leading(&'static [IdKind]),
    /// `keyword [=] values` entries, given the card's keyword set; the values
    /// of the listed keywords are ids.
    Keywords(&'static [&'static str], &'static [(&'static str, IdKind)]),
    /// [`Shape::Keywords`] whose ids may instead be a source distribution
    /// (`CEL=d1`, `CEL=fpos d2`), resolved through [`Context`].
    Source(&'static [&'static str], &'static [(&'static str, IdKind)]),
    /// Read by a function.
    Custom(fn(&Card, &DataHead, &Context, &mut CardRefs)),
}

/// One data card in the table.
struct Spec {
    /// The name's alphabetic part, lowercase.
    mnemonic: &'static str,
    /// What the name's trailing number is, if it is an id.
    name: Option<(IdKind, Role)>,
    values: Shape,
    vector: Option<Vector>,
}

const fn spec(
    mnemonic: &'static str,
    name: Option<(IdKind, Role)>,
    values: Shape,
    vector: Option<Vector>,
) -> Spec {
    Spec {
        mnemonic,
        name,
        values,
        vector,
    }
}

use IdKind::{Cell, Material, Surface, Tally, Transform, Universe};

const TALLY_DEF: Option<(IdKind, Role)> = Some((Tally, Role::Def));
const TALLY_TAG: Option<(IdKind, Role)> = Some((Tally, Role::Tag));
const CELLS: Option<Vector> = Some(Vector::Cell);

const SDEF_KEYWORDS: &[&str] = &[
    "cel", "sur", "erg", "tme", "dir", "vec", "nrm", "pos", "rad", "ext", "axs", "x", "y", "z",
    "ccc", "ara", "wgt", "eff", "par", "tr", "bem", "bap", "loc", "dat",
];
const SSR_KEYWORDS: &[&str] = &[
    "old", "cel", "new", "col", "wgt", "tr", "psc", "poa", "bcw", "axs", "ext",
];
const SSW_KEYWORDS: &[&str] = &["sym", "pty", "cel"];
const PTRAC_KEYWORDS: &[&str] = &[
    "buffer", "file", "max", "meph", "write", "conic", "event", "filter", "type", "nps", "cell",
    "surface", "tally", "value",
];
const PERT_KEYWORDS: &[&str] = &["cell", "mat", "rho", "method", "erg", "rxn"];
const FMESH_KEYWORDS: &[&str] = &[
    "geom", "origin", "axs", "vec", "imesh", "iints", "jmesh", "jints", "kmesh", "kints", "emesh",
    "eints", "enorm", "tmesh", "tints", "factor", "out", "tr", "inc", "type", "kclear",
];

/// Every data card that carries an id or holds one entry per cell or surface.
/// A card not listed carries none.
static TABLE: &[Spec] = &[
    // definitions, and cards named after one
    spec("m", Some((Material, Role::Def)), Shape::None, None),
    spec("mt", Some((Material, Role::Ref)), Shape::None, None),
    spec("mx", Some((Material, Role::Ref)), Shape::None, None),
    spec("tr", Some((Transform, Role::Def)), Shape::None, None),
    // tallies: `Fn` bins are cells or surfaces by the tally type
    spec("f", TALLY_DEF, Shape::Custom(tally_bins), None),
    spec(
        "fmesh",
        TALLY_DEF,
        Shape::Keywords(FMESH_KEYWORDS, &[("tr", Transform)]),
        None,
    ),
    spec("fic", TALLY_DEF, Shape::None, None),
    spec("fip", TALLY_DEF, Shape::None, None),
    spec("fir", TALLY_DEF, Shape::None, None),
    spec("cf", TALLY_TAG, Shape::List(Cell), None),
    spec("sf", TALLY_TAG, Shape::List(Surface), None),
    spec("fs", TALLY_TAG, Shape::List(Surface), None),
    spec("fm", TALLY_TAG, Shape::Custom(multiplier_materials), None),
    spec("fu", TALLY_TAG, Shape::Custom(user_bins), None),
    spec("pd", TALLY_TAG, Shape::None, CELLS),
    spec("fc", TALLY_TAG, Shape::None, None),
    spec("fq", TALLY_TAG, Shape::None, None),
    spec("ft", TALLY_TAG, Shape::None, None),
    spec("e", TALLY_TAG, Shape::None, None),
    spec("t", TALLY_TAG, Shape::None, None),
    spec("c", TALLY_TAG, Shape::None, None),
    spec("sd", TALLY_TAG, Shape::None, None),
    spec("de", TALLY_TAG, Shape::None, None),
    spec("df", TALLY_TAG, Shape::None, None),
    spec("em", TALLY_TAG, Shape::None, None),
    spec("tm", TALLY_TAG, Shape::None, None),
    spec("cm", TALLY_TAG, Shape::None, None),
    spec("tf", TALLY_TAG, Shape::None, None),
    spec("dd", TALLY_TAG, Shape::None, None),
    // sources: `SIn` / `DSn` hold ids when a source keyword names them
    spec(
        "sdef",
        None,
        Shape::Source(
            SDEF_KEYWORDS,
            &[
                ("cel", Cell),
                ("sur", Surface),
                ("tr", Transform),
                ("ccc", Cell),
            ],
        ),
        None,
    ),
    spec(
        "ssr",
        None,
        Shape::Source(
            SSR_KEYWORDS,
            &[
                ("old", Surface),
                ("cel", Cell),
                ("new", Surface),
                ("tr", Transform),
            ],
        ),
        None,
    ),
    spec("ssw", None, Shape::Custom(surface_source_write), None),
    spec("si", None, Shape::Custom(distribution), None),
    spec("ds", None, Shape::Custom(distribution), None),
    // output and variance reduction
    spec(
        "ptrac",
        None,
        Shape::Keywords(
            PTRAC_KEYWORDS,
            &[("cell", Cell), ("surface", Surface), ("tally", Tally)],
        ),
        None,
    ),
    spec(
        "pert",
        None,
        Shape::Keywords(PERT_KEYWORDS, &[("cell", Cell), ("mat", Material)]),
        None,
    ),
    spec("wwg", None, Shape::Leading(&[Tally, Cell]), None),
    spec("talnp", None, Shape::List(Tally), None),
    spec("histp", None, Shape::Custom(history_cells), None),
    // cell parameters given as data cards: one entry per cell
    spec("u", None, Shape::PerCell(Universe, Role::Def), CELLS),
    spec("fill", None, Shape::PerCell(Universe, Role::Ref), CELLS),
    spec("trcl", None, Shape::PerCell(Transform, Role::Ref), CELLS),
    spec("lat", None, Shape::None, CELLS),
    spec("imp", None, Shape::None, CELLS),
    spec("vol", None, Shape::None, CELLS),
    spec("pwt", None, Shape::None, CELLS),
    spec("ext", None, Shape::None, CELLS),
    spec("fcl", None, Shape::None, CELLS),
    spec("wwn", None, Shape::None, CELLS),
    spec("dxc", None, Shape::None, CELLS),
    spec("nonu", None, Shape::None, CELLS),
    spec("tmp", None, Shape::None, CELLS),
    spec("elpt", None, Shape::None, CELLS),
    spec("cosy", None, Shape::None, CELLS),
    spec("bflcl", None, Shape::None, CELLS),
    spec("unc", None, Shape::None, CELLS),
    spec("area", None, Shape::None, Some(Vector::Surface)),
];

fn lookup(mnemonic: &str) -> Option<&'static Spec> {
    TABLE.iter().find(|s| s.mnemonic == mnemonic)
}

/// Whether a data card with this mnemonic holds one entry per cell or surface.
pub(crate) fn vector(mnemonic: &str) -> Option<Vector> {
    lookup(mnemonic).and_then(|s| s.vector)
}

/// Every id `card` carries, given the model-wide `ctx`. Empty for a card that
/// is not a data card.
pub(crate) fn card_refs(card: &Card, ctx: &Context) -> CardRefs {
    let mut out = CardRefs::default();
    if card.kind() != CardKind::Data {
        return out;
    }
    let Some(head) = data::head(card) else {
        if let Some(&(columns, is_header)) = ctx.vertical.get(&card.slot()) {
            vertical_rows(card, &ctx.columns[columns], is_header, &mut out);
        }
        return out;
    };
    let Some(spec) = lookup(&head.mnemonic) else {
        return out;
    };
    if let (Some((kind, role)), Some(_)) = (spec.name, head.number) {
        out.refs.push(Ref {
            tok: head.name_tok,
            kind,
            role,
            in_name: true,
        });
    }
    let all = head.values_start..card.tokens().len();
    match spec.values {
        Shape::None => {}
        Shape::List(kind) => ids_in(card, all, kind, Role::Ref, Parens::Same, &mut out),
        Shape::PerCell(kind, role) => ids_in(card, all, kind, role, Parens::Transform, &mut out),
        Shape::Leading(kinds) => {
            let words = words_in(card, all);
            for (&tok, &kind) in words.iter().zip(kinds) {
                ids_in(card, tok..tok + 1, kind, Role::Ref, Parens::Same, &mut out);
            }
        }
        Shape::Keywords(keywords, refs) => {
            keyword_refs(card, head.values_start, keywords, refs, false, &mut out)
        }
        Shape::Source(keywords, refs) => {
            keyword_refs(card, head.values_start, keywords, refs, true, &mut out)
        }
        Shape::Custom(read) => read(card, &head, ctx, &mut out),
    }
    out
}

/// The id a reference token names, sign dropped: what to look up. `None` if
/// the token is not an id (a shortcut, a stray float).
pub(crate) fn ref_id(card: &Card, r: &Ref) -> Option<i64> {
    let text = card.token_text(r.tok);
    if r.in_name {
        return split_name(text).1;
    }
    id_text(text, r.kind).map(i64::abs)
}

/// The id part of a reference's text: before a glued lattice index (`2[0`),
/// and for a surface before a macrobody facet (`470.1`).
fn id_text(text: &str, kind: IdKind) -> Option<i64> {
    let text = text.split_once('[').map_or(text, |(id, _)| id);
    let text = match (kind, text.split_once('.')) {
        (IdKind::Surface, Some((whole, facet)))
            if !facet.is_empty() && facet.bytes().all(|b| b.is_ascii_digit()) =>
        {
            whole
        }
        _ => text,
    };
    parse_int(text)
}

// --- the model-wide context -----------------------------------------------

/// Header of a vertical-format block (`#  imp:n  u  fill`, then one row per
/// cell): what each column holds, and what a row's leading id names.
#[derive(Debug)]
pub(crate) struct Columns {
    columns: Vec<Option<(IdKind, Role)>>,
    row_id: IdKind,
}

/// What renumber and validate need to know about other cards to read one:
/// which source distributions hold ids, which tallies have `FT ICD`, and the
/// vertical-format blocks.
#[derive(Debug, Default)]
pub(crate) struct Context {
    dists: FxHashMap<i64, IdKind>,
    icd: FxHashSet<i64>,
    columns: Vec<Columns>,
    /// Slot of each card in a vertical block: its header and whether this is
    /// the `#` card itself (whose first line is the header, not a row).
    vertical: FxHashMap<u32, (usize, bool)>,
}

impl Context {
    pub(crate) fn new(cst: &Cst) -> Context {
        let mut ctx = Context::default();
        let mut roots: Vec<(i64, IdKind)> = Vec::new();
        let mut children: FxHashMap<i64, Vec<i64>> = FxHashMap::default();
        let mut open: Option<usize> = None;

        for card in cst.cards() {
            if card.kind() != CardKind::Data {
                continue;
            }
            let Some(head) = data::head(card) else {
                match sig(card, 0).and_then(|i| kind_at(card, i)) {
                    Some(SyntaxKind::Hash) => {
                        ctx.columns.push(vertical_header(card));
                        open = Some(ctx.columns.len() - 1);
                        ctx.vertical
                            .insert(card.slot(), (ctx.columns.len() - 1, true));
                    }
                    Some(SyntaxKind::Number) if open.is_some() => {
                        ctx.vertical.insert(card.slot(), (open.unwrap(), false));
                    }
                    _ => open = None,
                }
                continue;
            };
            open = None;
            match head.mnemonic.as_str() {
                "sdef" | "ssr" => {
                    let Some(Spec {
                        values: Shape::Source(keywords, refs),
                        ..
                    }) = lookup(&head.mnemonic)
                    else {
                        continue;
                    };
                    let Ok(entries) = keyword_entries(card, head.values_start, keywords) else {
                        continue;
                    };
                    for e in entries {
                        let Some(kind) = ref_kind(refs, e.name) else {
                            continue;
                        };
                        for tok in e.values.word_tokens() {
                            if let Some(n) = distribution_word(card.token_text(tok)) {
                                roots.push((n, kind));
                            }
                        }
                    }
                }
                "si" | "ds" => {
                    let (Some(n), Some((option, rest))) = (head.number, option(card, &head)) else {
                        continue;
                    };
                    let words = words_in(card, rest..card.tokens().len());
                    let listed: Vec<usize> = match option.as_str() {
                        "s" => words,
                        "q" if head.mnemonic == "ds" => {
                            words.into_iter().skip(1).step_by(2).collect()
                        }
                        _ => continue,
                    };
                    let entry = children.entry(n).or_default();
                    for tok in listed {
                        let text = card.token_text(tok);
                        if let Some(d) = distribution_word(text).or_else(|| parse_int(text)) {
                            entry.push(d);
                        }
                    }
                }
                "ft" => {
                    let icd = words_in(card, head.values_start..card.tokens().len())
                        .into_iter()
                        .any(|t| card.token_text(t).eq_ignore_ascii_case("icd"));
                    if let (true, Some(n)) = (icd, head.number) {
                        ctx.icd.insert(n);
                    }
                }
                _ => {}
            }
        }

        // A distribution named by a source keyword holds its ids; one an `S`
        // or `Q` distribution lists inherits that, at any depth.
        while let Some((n, kind)) = roots.pop() {
            if ctx.dists.contains_key(&n) {
                continue;
            }
            ctx.dists.insert(n, kind);
            if let Some(list) = children.get(&n) {
                roots.extend(list.iter().map(|&d| (d, kind)));
            }
        }
        ctx
    }
}

/// `d12` -> 12: a source distribution named on a source keyword.
fn distribution_word(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['d', 'D'])?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse().ok())
        .flatten()
}

/// The option letter of an `SIn` / `DSn` card (`l`, `s`, `q`, ...), lowercase,
/// and the token after it; `None` without one.
fn option(card: &Card, head: &DataHead) -> Option<(String, usize)> {
    let tok = sig(card, head.values_start)?;
    if kind_at(card, tok) != Some(SyntaxKind::Ident) {
        return None;
    }
    let text = card.token_text(tok).to_ascii_lowercase();
    matches!(text.as_str(), "h" | "l" | "a" | "s" | "q" | "t").then_some((text, tok + 1))
}

fn ref_kind(refs: &[(&str, IdKind)], keyword: &str) -> Option<IdKind> {
    refs.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(keyword))
        .map(|&(_, kind)| kind)
}

// --- readers ----------------------------------------------------------------

/// What parenthesised groups among ids are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Parens {
    /// Ids like the rest (tally bin groups `(1 2)`).
    Same,
    /// Not ids (lattice indices in a source cell path).
    Skip,
    /// A one-number group is a transform; a longer one an inline transform.
    Transform,
}

/// The significant tokens in `range`.
fn words_in(card: &Card, range: Range<usize>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = range.start;
    while let Some(k) = sig(card, i).filter(|&k| k < range.end) {
        out.push(k);
        i = k + 1;
    }
    out
}

/// Every number in `range` is an id of `kind`, but for lattice indices in
/// `[...]`, parenthesised groups as `parens` says, and shortcuts.
fn ids_in(
    card: &Card,
    range: Range<usize>,
    kind: IdKind,
    role: Role,
    parens: Parens,
    out: &mut CardRefs,
) {
    let mut depth = 0i32;
    let mut brackets = false;
    let mut group: Vec<usize> = Vec::new();
    for k in words_in(card, range.clone()) {
        let text = card.token_text(k);
        match kind_at(card, k) {
            Some(SyntaxKind::LParen) => {
                depth += 1;
                group.clear();
            }
            Some(SyntaxKind::RParen) => {
                depth -= 1;
                if parens == Parens::Transform && depth == 0 && group.len() == 1 {
                    let tok = group[0];
                    if parse_int(card.token_text(tok)).is_some() {
                        out.push(tok, Transform, Role::Ref);
                    }
                }
                group.clear();
            }
            Some(SyntaxKind::Number) => {
                if depth > 0 && parens != Parens::Same {
                    group.push(k);
                } else if !brackets {
                    id_word(card, k, kind, role, out);
                }
                if text.contains('[') {
                    brackets = true;
                }
                if text.contains(']') {
                    brackets = false;
                }
            }
            Some(SyntaxKind::Ident) => shortcut_word(card, k, kind, out),
            _ => {}
        }
    }
    out.runs.push(Run {
        kind,
        range,
        skip_parens: parens != Parens::Same,
    });
}

/// A number among ids: an id, a shortcut, or something no renumber can follow.
fn id_word(card: &Card, k: usize, kind: IdKind, role: Role, out: &mut CardRefs) {
    let text = card.token_text(k);
    if id_text(text, kind).is_some() {
        out.push(k, kind, role);
    } else if Shortcut::parse(text).is_some() {
        shortcut_word(card, k, kind, out);
    } else {
        out.unread(kind, k..k + 1, format!("`{text}` is not a {kind} number"));
    }
}

/// `xM` and `nLOG` among ids stand for ids no map can carry over.
fn shortcut_word(card: &Card, k: usize, kind: IdKind, out: &mut CardRefs) {
    let text = card.token_text(k);
    if let Some(Shortcut::Multiply(_) | Shortcut::Interpolate { log: true, .. }) =
        Shortcut::parse(text)
    {
        out.unread(
            kind,
            k..k + 1,
            format!("`{text}` among {kind} numbers stands for ids it does not write"),
        );
    }
}

/// `keyword [=] values` entries from token `from`; the values of the keywords
/// in `refs` are ids. With `distributions`, a `dN` or `fVAR` word there names
/// a source distribution (resolved by [`Context`]); any other word ends the
/// ids, and is reported, since what follows belongs to a keyword this table
/// does not know.
fn keyword_refs(
    card: &Card,
    from: usize,
    keywords: &[&str],
    refs: &[(&str, IdKind)],
    distributions: bool,
    out: &mut CardRefs,
) {
    let end = card.tokens().len();
    let entries = match keyword_entries(card, from, keywords) {
        Ok(entries) => entries,
        Err(e) => {
            for &(_, kind) in refs {
                out.unread(kind, from..end, format!("its keywords cannot be read: {e}"));
            }
            return;
        }
    };
    for e in entries {
        let Some(kind) = ref_kind(refs, e.name) else {
            continue;
        };
        let range = e.values.tokens();
        let mut stop = range.end;
        for tok in e.values.word_tokens() {
            let text = card.token_text(tok);
            if kind_at(card, tok) != Some(SyntaxKind::Ident) || Shortcut::parse(text).is_some() {
                continue;
            }
            let dist = distributions
                && (distribution_word(text).is_some()
                    || text.starts_with(['f', 'F']) && text.len() > 1);
            if !dist {
                out.unread(
                    kind,
                    tok..range.end,
                    format!("`{text}` after `{}` is not a {kind} number", e.name),
                );
                stop = tok;
                break;
            }
        }
        ids_in(card, range.start..stop, kind, Role::Ref, Parens::Skip, out);
    }
}

/// `Fn` bins: surfaces for types 1 and 2, cells for 4, 6, 7 and 8, with
/// `( ... )` groups, `<` chains and `[...]` lattice indices.
fn tally_bins(card: &Card, head: &DataHead, _: &Context, out: &mut CardRefs) {
    let kind = match head.number.map(|n| n % 10) {
        Some(1 | 2) => Surface,
        Some(4 | 6 | 7 | 8) => Cell,
        _ => return,
    };
    let range = head.values_start..card.tokens().len();
    let mut brackets = false;
    for k in words_in(card, range.clone()) {
        let text = card.token_text(k);
        if kind_at(card, k) == Some(SyntaxKind::Number) && !brackets {
            id_word(card, k, kind, Role::Ref, out);
        } else if kind_at(card, k) == Some(SyntaxKind::Ident) {
            shortcut_word(card, k, kind, out);
        }
        if text.contains('[') {
            brackets = true;
        }
        if text.contains(']') {
            brackets = false;
        }
    }
    out.runs.push(Run {
        kind,
        range,
        skip_parens: false,
    });
}

/// `FMn` multiplier sets `(c m reactions…)`: `m` is a material, and for an
/// attenuator set `(c -1 m1 px1 m2 px2 …)` every `mi` is. Without parentheses
/// the whole card is one set.
fn multiplier_materials(card: &Card, head: &DataHead, _: &Context, out: &mut CardRefs) {
    let range = head.values_start..card.tokens().len();
    let words = words_in(card, range);
    let grouped = words
        .first()
        .is_some_and(|&k| kind_at(card, k) == Some(SyntaxKind::LParen));
    let mut sets: Vec<Vec<usize>> = Vec::new();
    let mut depth = 0i32;
    if !grouped {
        sets.push(Vec::new());
    }
    for k in words {
        match kind_at(card, k) {
            Some(SyntaxKind::LParen) => {
                depth += 1;
                if grouped && depth == 1 {
                    sets.push(Vec::new());
                }
            }
            Some(SyntaxKind::RParen) => depth -= 1,
            Some(SyntaxKind::Number) if depth == i32::from(grouped) => {
                if let Some(set) = sets.last_mut() {
                    set.push(k);
                }
            }
            _ => {}
        }
    }
    for set in sets {
        let Some(&m) = set.get(1) else { continue };
        if parse_int(card.token_text(m)) == Some(-1) {
            for &mi in set.iter().skip(2).step_by(2) {
                id_word(card, mi, Material, Role::Ref, out);
            }
        } else {
            id_word(card, m, Material, Role::Ref, out);
        }
    }
}

/// `FUn` bins are cells when the tally's `FTn` has `ICD`.
fn user_bins(card: &Card, head: &DataHead, ctx: &Context, out: &mut CardRefs) {
    if head.number.is_some_and(|n| ctx.icd.contains(&n)) {
        let range = head.values_start..card.tokens().len();
        ids_in(card, range, Cell, Role::Ref, Parens::Same, out);
    }
}

/// `SIn` / `DSn` values are ids when a source keyword names the distribution
/// (a cell path `c1:c2(i j k):c3` included). `S` and `Q` list distributions,
/// which [`Context`] resolves; a `T` distribution's values are not read.
fn distribution(card: &Card, head: &DataHead, ctx: &Context, out: &mut CardRefs) {
    let Some(&kind) = head.number.and_then(|n| ctx.dists.get(&n)) else {
        return;
    };
    let end = card.tokens().len();
    let (option, start) = option(card, head).unwrap_or((String::new(), head.values_start));
    match option.as_str() {
        "s" | "q" => {}
        "t" => out.unread(
            kind,
            head.values_start..end,
            format!("the {kind} numbers of a `T` distribution are not read"),
        ),
        _ => ids_in(card, start..end, kind, Role::Ref, Parens::Skip, out),
    }
}

/// `SSW s1 s2 … (c1 c2 …) … keywords`: signed surfaces, the cells in
/// parentheses after them, then `SYM`, `PTY`, `CEL=` cells.
fn surface_source_write(card: &Card, head: &DataHead, _: &Context, out: &mut CardRefs) {
    let end = card.tokens().len();
    let words = words_in(card, head.values_start..end);
    let keywords_at = words
        .iter()
        .copied()
        .find(|&k| {
            kind_at(card, k) == Some(SyntaxKind::Ident)
                && Shortcut::parse(card.token_text(k)).is_none()
        })
        .unwrap_or(end);
    let prefix = head.values_start..keywords_at;
    ids_in(card, prefix.clone(), Surface, Role::Ref, Parens::Skip, out);
    let mut open = None;
    for k in words_in(card, prefix) {
        match kind_at(card, k) {
            Some(SyntaxKind::LParen) => open = Some(k + 1),
            Some(SyntaxKind::RParen) => {
                if let Some(from) = open.take() {
                    ids_in(card, from..k, Cell, Role::Ref, Parens::Same, out);
                }
            }
            _ => {}
        }
    }
    if keywords_at < end {
        keyword_refs(
            card,
            keywords_at,
            SSW_KEYWORDS,
            &[("cel", Cell)],
            false,
            out,
        );
    }
}

/// `HISTP -lhist c1 c2 …`: cells after an optional negative record size.
fn history_cells(card: &Card, head: &DataHead, _: &Context, out: &mut CardRefs) {
    let end = card.tokens().len();
    let mut start = head.values_start;
    if let Some(first) = sig(card, start) {
        if parse_int(card.token_text(first)).is_some_and(|v| v < 0) {
            start = first + 1;
        }
    }
    ids_in(card, start..end, Cell, Role::Ref, Parens::Same, out);
}

/// Read a `#` header: one column per name, and whether rows name surfaces
/// (every column is a per-surface card) or cells.
fn vertical_header(card: &Card) -> Columns {
    let lines = lines(card);
    let header = lines.first().map(Vec::as_slice).unwrap_or_default();
    let mut columns = Vec::new();
    let mut surfaces = true;
    for &k in header {
        let is_name = kind_at(card, k) == Some(SyntaxKind::Ident)
            && prev(card, k).is_none_or(|j| kind_at(card, j) != Some(SyntaxKind::Colon));
        if !is_name {
            continue;
        }
        let name = card.token_text(k).to_ascii_lowercase();
        let spec = lookup(split_name(&name).0);
        columns.push(spec.and_then(|s| match s.values {
            Shape::PerCell(kind, role) => Some((kind, role)),
            _ => None,
        }));
        surfaces &= spec.is_some_and(|s| s.vector == Some(Vector::Surface));
    }
    Columns {
        row_id: if surfaces && !columns.is_empty() {
            Surface
        } else {
            Cell
        },
        columns,
    }
}

/// What the rows of the vertical-format block headed by `card` stand for.
pub(crate) fn vertical_rows_are(card: &Card) -> Vector {
    match vertical_header(card).row_id {
        Surface => Vector::Surface,
        _ => Vector::Cell,
    }
}

/// How many columns the `#` header `card` names.
pub(crate) fn vertical_columns(card: &Card) -> usize {
    vertical_header(card).columns.len()
}

/// The rows of a vertical-format card: each line is one cell (or surface),
/// led by its id when it has one value more than there are columns.
fn vertical_rows(card: &Card, header: &Columns, is_header: bool, out: &mut CardRefs) {
    let n = header.columns.len();
    let lines = lines(card);
    for row in lines.iter().skip(usize::from(is_header)) {
        let mut shortcuts = false;
        let count: usize = row
            .iter()
            .map(|&k| match Shortcut::parse(card.token_text(k)) {
                Some(Shortcut::Jump(m) | Shortcut::Repeat(m)) => {
                    shortcuts = true;
                    m
                }
                Some(_) => {
                    shortcuts = true;
                    1
                }
                None => 1,
            })
            .sum();
        let span = row[0]..row[row.len() - 1] + 1;
        let values = if count == n + 1 {
            id_word(card, row[0], header.row_id, Role::Ref, out);
            &row[1..]
        } else if count == n {
            row.as_slice()
        } else {
            let reason = format!("a vertical-format row of {count} values under {n} columns");
            out.unread(header.row_id, span.clone(), reason.clone());
            for (kind, _) in header.columns.iter().flatten() {
                out.unread(*kind, span.clone(), reason.clone());
            }
            continue;
        };
        for (column, &k) in header.columns.iter().zip(values) {
            let Some((kind, role)) = *column else {
                continue;
            };
            if shortcuts {
                out.unread(
                    kind,
                    span.clone(),
                    "a vertical-format row with shortcuts: its columns are not read".into(),
                );
                break;
            }
            id_word(card, k, kind, role, out);
        }
    }
}

/// The significant tokens of `card`, one list per line it spans.
pub(crate) fn lines(card: &Card) -> Vec<Vec<usize>> {
    let text = card.text();
    let tokens = card.tokens();
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut current = Vec::new();
    let mut last_end = 0usize;
    for (k, t) in tokens.iter().enumerate() {
        if text[last_end..t.start as usize].contains('\n') && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        last_end = t.end() as usize;
        if !t.is_trivia() {
            current.push(k);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// A data card's name as written (`sdef`, `FM4`), or `#` for a vertical-format
/// card: how a problem with it is reported.
pub(crate) fn card_name(card: &Card) -> String {
    match data::head(card) {
        Some(head) => card.token_text(head.name_tok).to_owned(),
        None => "#".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use crate::{IdKind, Model, Problem};

    /// A model with cells 1, 2, 3 and surfaces 1, 2, 3, then `data`.
    fn model(data: &str) -> Model {
        Model::parse(&format!(
            "t\n1 1 -1 -1 imp:n=1\n2 0 1 -2 imp:n=1\n3 0 2 imp:n=0\n\n1 so 1\n2 so 2\n3 so 3\n\nm1 1001 1\ntr5 1 0 0\n{data}"
        ))
    }

    fn data_problems(m: &Model) -> Vec<String> {
        m.validate()
            .iter()
            .filter(|p| matches!(p, Problem::UndefinedInDataCard { .. }))
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn tally_companions_follow_cells_and_surfaces() {
        let mut m = model("f4:n 1 2\ncf4 2 3\nf2:n 1\nsf2 2\nfs2 -3 1 t\n");
        m.renumber(IdKind::Cell, |i| i + 10);
        m.renumber(IdKind::Surface, |i| i + 20);
        let out = m.to_source();
        assert!(
            out.contains("f4:n 11 12\ncf4 12 13\nf2:n 21\nsf2 22\nfs2 -23 21 t\n"),
            "{out}"
        );
    }

    #[test]
    fn multiplier_materials_follow_materials() {
        let mut m = model(
            "m2 8016 1\nf4:n 1\nfm4 (1 1 102) (2 2 -4 (1 2)) (1 -1 1 0.5 2 0.2)\nfm14 -1 2 102\n",
        );
        m.renumber(IdKind::Material, |i| i * 10);
        let out = m.to_source();
        assert!(
            out.contains("fm4 (1 10 102) (2 20 -4 (1 2)) (1 -1 10 0.5 20 0.2)"),
            "{out}"
        );
        assert!(out.contains("fm14 -1 20 102"), "{out}");
    }

    #[test]
    fn keyword_cards_follow_their_ids() {
        let mut m = model(
            "fmesh14:n origin=0 0 0 imesh=1 jmesh=1 kmesh=1 tr=5\n\
             ptrac file=asc cell=1 2 surface=3 tally=14\n\
             pert1:n cell=1 2 mat=1 rho=-2\nwwg 14 2 0\ntalnp 14\nhistp -100 1 3\n",
        );
        m.renumber(IdKind::Cell, |i| i + 100);
        m.renumber(IdKind::Surface, |i| i + 200);
        m.renumber(IdKind::Material, |i| i + 300);
        m.renumber(IdKind::Transform, |i| i + 400);
        m.renumber(IdKind::Tally, |i| i + 10);
        let out = m.to_source();
        assert!(
            out.contains("fmesh24:n origin=0 0 0 imesh=1 jmesh=1 kmesh=1 tr=405"),
            "{out}"
        );
        assert!(
            out.contains("ptrac file=asc cell=101 102 surface=203 tally=24"),
            "{out}"
        );
        assert!(out.contains("pert1:n cell=101 102 mat=301 rho=-2"), "{out}");
        assert!(
            out.contains("wwg 24 102 0\ntalnp 24\nhistp -100 101 103"),
            "{out}"
        );
    }

    #[test]
    fn source_distributions_follow_what_names_them() {
        let src = "sdef cel=d1 sur=3 tr=5 pos=d2 erg=d4\nsi1 s 3 4\nsp1 1 1\nsi2 l 0 0 0\n\
                   ds3 l 1 2\nsi4 l 3:1(0 0 0) 2\nsi5 h 1 2\nds6 s 7\nsi7 l 2\n";
        let mut m = model(src);
        m.renumber(IdKind::Cell, |i| i + 100);
        let out = m.to_source();
        // si1 lists distributions; si4 is reached through it, a path with a
        // lattice index; si2 (positions) and si5 (energies) are not cells
        assert!(
            out.contains("si1 s 3 4\nsp1 1 1\nsi2 l 0 0 0\nds3 l 101 102\n"),
            "{out}"
        );
        assert!(
            out.contains("si4 l 103:101(0 0 0) 102\nsi5 h 1 2\nds6 s 7\nsi7 l 2\n"),
            "{out}"
        );
        m.renumber(IdKind::Surface, |i| i + 200);
        m.renumber(IdKind::Transform, |i| i + 10);
        assert!(m.to_source().contains("sdef cel=d1 sur=203 tr=15"));
        // a dependent cell distribution: `cel=fpos d6`, `ds6 s 7`
        let mut m = model("sdef pos=d2 cel=fpos d6\nsi2 l 0 0 0\nds6 s 7\nsi7 l 2\n");
        m.renumber(IdKind::Cell, |i| i + 100);
        assert!(m.to_source().contains("si7 l 102"), "{}", m.to_source());
    }

    #[test]
    fn surface_source_and_icd_bins() {
        let mut m = model("ssw 2 -3 (1 2) 1 cel=3\nssr old=2 cel=1 new=3 tr=5\nf5:n 0 0 0 1\nft5 icd\nfu5 1 3\nfu15 1 3\n");
        m.renumber(IdKind::Cell, |i| i + 100);
        m.renumber(IdKind::Surface, |i| i + 200);
        let out = m.to_source();
        assert!(out.contains("ssw 202 -203 (101 102) 201 cel=103"), "{out}");
        assert!(out.contains("ssr old=202 cel=101 new=203 tr=5"), "{out}");
        // only the tally with `FT ICD` has cell bins
        assert!(out.contains("fu5 101 103\nfu15 1 3"), "{out}");
    }

    #[test]
    fn cell_parameter_data_cards_follow_universes_and_transforms() {
        let mut m = model("u 0 7 7\nfill 7 (5) 0 j\n*trcl 0 5 0\n");
        m.renumber(IdKind::Universe, |i| i + 1);
        m.renumber(IdKind::Transform, |i| i + 1);
        let out = m.to_source();
        assert!(
            out.contains("u 0 8 8\nfill 8 (6) 0 j\n*trcl 0 6 0\n"),
            "{out}"
        );
        assert_eq!(m.universe_ids(), [8]);
    }

    #[test]
    fn vertical_rows_follow_cells_and_universes() {
        let mut m = model("#  imp:n  u\n1  1  0\n2  1  4\n3  0  4\n");
        m.renumber(IdKind::Cell, |i| i * 10);
        m.renumber(IdKind::Universe, |i| i + 1);
        let out = m.to_source();
        assert!(
            out.contains("#  imp:n  u\n10  1  0\n20  1  5\n30  0  5\n"),
            "{out}"
        );
        // rows without an id column are positional: only columns move
        let mut m = model("#  imp:n  u\n     1  0\n     1  4\n     0  4\n");
        m.renumber(IdKind::Cell, |i| i * 10);
        m.renumber(IdKind::Universe, |i| i + 1);
        assert!(m
            .to_source()
            .contains("#  imp:n  u\n     1  0\n     1  5\n     0  5\n"));
    }

    #[test]
    fn ids_a_renumber_cannot_follow_are_reported() {
        let mut m =
            model("cf4 1 2M\nsdef cel=d1\nsi1 t 1 2\nptrac cell=1 bogus=2\n#  imp:n\n1 1 1\n");
        let unfollowed: Vec<String> = m
            .renumber(IdKind::Cell, |i| i + 100)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            unfollowed,
            [
                "cf4: `2M` among cell numbers stands for ids it does not write",
                "si1: the cell numbers of a `T` distribution are not read",
                "ptrac: `bogus` after `cell` is not a cell number",
                "#: a vertical-format row of 3 values under 1 columns",
            ]
        );
        assert!(m.renumber(IdKind::Material, |i| i).is_empty());
    }

    #[test]
    fn validate_reports_dangling_data_card_ids() {
        let m = model(
            "f4:n 1 9\ncf4 8\nfm4 (1 7 102)\nfmesh14:n origin=0 0 0 tr=6\nsdef cel=d1 sur=9\nsi1 l 1 99\n\
             ptrac tally=24\nu 0 3 0\nfill 0 0 3\nfill 4\n#  vol\n77 1\n",
        );
        assert_eq!(
            data_problems(&m),
            [
                "data card #: references undefined cell 77",
                "data card cf4: references undefined cell 8",
                "data card f4: references undefined cell 9",
                "data card fill: references undefined universe 4",
                "data card fm4: references undefined material 7",
                "data card fmesh14: references undefined transform 6",
                "data card ptrac: references undefined tally 24",
                "data card sdef: references undefined surface 9",
                "data card si1: references undefined cell 99",
            ]
        );
        // `u 0 3 0` declares universe 3, so `fill 0 0 3` resolves
        assert!(m
            .validate()
            .iter()
            .all(|p| !p.to_string().contains("universe 3")));
    }

    #[test]
    fn renumber_without_data_references_is_lossless() {
        let src = "u 0 7 7\nfill 7 (5) 0 j\nf4:n 1 2I 3\nsdef cel=d1\nsi1 l 1 2\n#  imp:n\n1 1\n";
        let mut m = model(src);
        let before = m.to_source();
        for kind in [
            IdKind::Cell,
            IdKind::Surface,
            IdKind::Universe,
            IdKind::Tally,
        ] {
            assert!(m.renumber(kind, |i| i).is_empty());
        }
        assert_eq!(m.to_source(), before);
    }
}
