//! Borrowed, typed views over individual cards.
//!
//! A view is `(model, slot)` — two words. It projects on demand from the card's
//! own tokens, so a read always reflects current state and there is nothing to
//! flush or materialize. Views are `Copy` and read-only; edits go through the
//! mutable handles in `handle.rs` (`Model::cell_mut`, ...).
//!
//! The only way a view goes stale is if *its own* card is removed, which is
//! detected (`Model::cell_at` returns `None`) rather than silently misread.
//!
//! Getters come in two kinds. A field every well-formed card has (a cell's
//! id, a surface's mnemonic) is an `Option`, `None` when the card is
//! malformed, which [`Cell::well_formed`] and [`Cell::diagnostics`] then
//! report. A value that may be absent or unreadable (a cell's `U=`, `FILL`,
//! a surface's coefficients) is a `Result` that is `Err` exactly when the
//! card has a diagnostic for it.

use migjorn_syntax::Card;

use crate::affine::Affine;
use crate::cell::{self, CellParam, GeometryTerm, ParamSpan, SurfaceRef};
use crate::data::{self, DataHead};
use crate::diagnostic::{Diagnostic, ReadError};
use crate::expr::{self, Expr};
use crate::model::Model;
use crate::param::{self, Fill, TransformSpec};
use crate::scan::{byte_span, sig, split_name};
use crate::surface;
use crate::tally::{self, TallyBin};
use crate::values::{self, KeywordEntry, Values};

macro_rules! view {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy)]
        pub struct $name<'a> {
            model: &'a Model,
            slot: u32,
        }

        impl<'a> $name<'a> {
            pub(crate) fn new(model: &'a Model, slot: u32) -> Self {
                Self { model, slot }
            }

            /// The stable slot this view resolves through.
            pub fn slot(&self) -> u32 {
                self.slot
            }

            /// The card's tokens and text, for reads the typed getters do not
            /// cover. `None` once this card has been removed.
            pub fn card(&self) -> Option<&'a Card> {
                self.model.card(self.slot)
            }

            fn require(&self) -> &'a Card {
                self.card().expect("view refers to a removed card")
            }

            /// This card's exact current text, its line terminator included.
            pub fn text(&self) -> &'a str {
                self.require().text()
            }

            /// The 1-based line, in [`Model::to_source`] as it reads now, of
            /// the card's first token (comment lines above it not counted).
            ///
            /// The first read after an edit places every card in one pass over
            /// the text; later reads are O(1) until the next edit.
            pub fn line(&self) -> usize {
                self.model
                    .line_of(self.slot)
                    .expect("view refers to a removed card")
            }

            /// The inline `$` comments, in order, each the text after the `$`
            /// with surrounding whitespace (and any `\r`) trimmed.
            pub fn comments(&self) -> Vec<&'a str> {
                self.require().inline_comments().collect()
            }

            /// The `c` comment lines directly above the card (no blank line
            /// between), each the text after the `c`, trimmed. A comment
            /// block followed by a blank line is not any card's header.
            pub fn header(&self) -> Vec<&'a str> {
                self.require().header_comments().collect()
            }

            /// Every problem with this card as it reads now: what
            /// `Model::diagnostics` reported for it at parse, recomputed so it
            /// follows edits. Spans are relative to [`Self::text`], and `slot`
            /// is this card's. Duplicate ids are a model-wide check and only
            /// appear in `Model::diagnostics`.
            pub fn diagnostics(&self) -> Vec<Diagnostic> {
                crate::model::card_diagnostics(self.require(), self.slot)
            }
        }

        impl std::fmt::Debug for $name<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.card() {
                    Some(card) => write!(f, "{}({:?})", stringify!($name), card.text().trim_end()),
                    None => write!(f, "{}(<removed>)", stringify!($name)),
                }
            }
        }
    };
}

view!(Cell, "A cell card.");
view!(Surface, "A surface card.");
view!(Material, "An `Mn` material card.");
view!(Transform, "A `TRn` / `*TRn` transform card.");
view!(DataCard, "Any data card, `Mn` and `TRn` included.");

/// A cell parameter's value error, with its span in the card's text.
fn read_error(card: &Card, e: param::ValueError) -> ReadError {
    ReadError::new(e.message, byte_span(card, e.tokens))
}

impl<'a> Cell<'a> {
    pub fn id(&self) -> Option<i64> {
        cell::layout(self.require()).id
    }

    /// Material number; `0` means void, and then there is no density field.
    pub fn material(&self) -> Option<i64> {
        cell::layout(self.require()).material
    }

    /// The density as written: negative is g/cm³, positive is atoms/b·cm.
    /// `None` for a void cell.
    pub fn density(&self) -> Option<f64> {
        cell::layout(self.require()).density
    }

    pub fn is_void(&self) -> bool {
        cell::layout(self.require()).material == Some(0)
    }

    /// Base cell of a `LIKE n BUT` card.
    pub fn like(&self) -> Option<i64> {
        cell::layout(self.require()).like
    }

    /// The geometry expression as a flat list of terms, in file order:
    /// signed surfaces, `#n` / `#` complements, `(`, `)` and `:`. This is the
    /// list [`crate::CellMut::set_geometry_term`] addresses.
    pub fn geometry(&self) -> Vec<GeometryTerm> {
        let card = self.require();
        cell::walk_geometry(card, &cell::layout(card).geometry)
    }

    /// The geometry expression as a tree, precedence applied (see [`Expr`]).
    ///
    /// `Err` exactly when the geometry has a diagnostic, naming the first
    /// problem and the token at fault: an unbalanced parenthesis, a `:` with
    /// no operand on one side, an empty `()`, a `#` with no cell or group
    /// after it, or a number that is not a surface or cell reference. A
    /// `LIKE n BUT` cell has no geometry of its own, and is an `Err` too.
    pub fn geometry_expr(&self) -> Result<Expr, ReadError> {
        let card = self.require();
        expr::build(card, &cell::layout(card).geometry)
    }

    /// The geometry expression's exact source text, trimmed.
    pub fn geometry_text(&self) -> String {
        let card = self.require();
        cell::geometry_text(card, &cell::layout(card).geometry)
    }

    /// Surface references in file order, facets included: `-470.1` is
    /// `SurfaceRef { id: 470, facet: Some(1), negative: true }`. A number that
    /// is not a valid reference is left out (and the cell is not well formed).
    /// Numbers inside a `#( … )` region count; a bare `#n` is a cell.
    pub fn surface_refs(&self) -> Vec<SurfaceRef> {
        self.geometry().iter().filter_map(|t| t.surface).collect()
    }

    /// The signed surface numbers, in file order: `-1` keeps its sense, and a
    /// facet counts as its macrobody (`-470.1` is `-470`).
    pub fn signed_surfaces(&self) -> Vec<i64> {
        self.surface_refs()
            .iter()
            .map(SurfaceRef::signed_id)
            .collect()
    }

    /// The surface numbers the geometry references, in file order, without
    /// sense or facet.
    pub fn surface_ids(&self) -> Vec<i64> {
        self.surface_refs().iter().map(|r| r.id).collect()
    }

    /// Cells referenced by a `#n` complement, plus a `LIKE n` base.
    pub fn cell_refs(&self) -> Vec<i64> {
        let card = self.require();
        let l = cell::layout(card);
        let mut out: Vec<i64> = cell::walk_geometry(card, &l.geometry)
            .iter()
            .filter_map(|t| t.cell)
            .collect();
        if let Some(base) = l.like {
            out.push(base);
        }
        out
    }

    /// The keyword parameters, in file order.
    pub fn params(&self) -> Vec<CellParam> {
        let card = self.require();
        cell::params(card, &cell::layout(card).params)
    }

    /// The first parameter with this qualified key (`imp:n`, `vol`, `*fill`
    /// is `fill`), case ignored.
    pub fn param(&self, key: &str) -> Option<CellParam> {
        self.params()
            .into_iter()
            .find(|p| p.qualified_key().eq_ignore_ascii_case(key))
    }

    /// The first parameter named `key` (any particle, starred or not).
    fn param_span(&self, key: &str) -> Option<ParamSpan> {
        let card = self.require();
        cell::param_spans(card, &cell::layout(card).params)
            .0
            .into_iter()
            .find(|p| p.key(card).eq_ignore_ascii_case(key))
    }

    /// Read the first `key` parameter with `read`: `Ok(None)` when the cell
    /// has none. MCNP uses the first of a repeated parameter, and so does this.
    fn read<T>(
        &self,
        key: &str,
        read: impl FnOnce(&Card, &ParamSpan) -> Result<T, param::ValueError>,
    ) -> Result<Option<T>, ReadError> {
        let card = self.require();
        match self.param_span(key) {
            None => Ok(None),
            Some(p) => read(card, &p).map(Some).map_err(|e| read_error(card, e)),
        }
    }

    /// `U=`, the universe this cell belongs to. `None`: level 0.
    pub fn universe(&self) -> Result<Option<i64>, ReadError> {
        self.read("u", |c, p| param::read_int(c, "U", &p.value_tokens))
    }

    /// `MAT=`, the material a `LIKE n BUT` cell switches to (`0` is void).
    pub fn material_override(&self) -> Result<Option<i64>, ReadError> {
        self.read("mat", |c, p| param::read_material(c, &p.value_tokens))
    }

    /// `RHO=`, the density a `LIKE n BUT` cell switches to, sign as written.
    pub fn density_override(&self) -> Result<Option<f64>, ReadError> {
        self.read("rho", |c, p| param::read_float(c, "RHO", &p.value_tokens))
    }

    /// `LAT=`: `1` (hexahedral), `2` (hexagonal prism), or `0` (not a
    /// lattice; MCNP accepts it).
    pub fn lattice(&self) -> Result<Option<u8>, ReadError> {
        self.read("lat", |c, p| param::read_lattice(c, &p.value_tokens))
    }

    /// The importance of `particle` (`"n"`, `"p"`, case ignored), from the
    /// first `IMP:` parameter whose particle list names it: `IMP:N=1`,
    /// `IMP:N,P=0`.
    pub fn importance(&self, particle: &str) -> Result<Option<f64>, ReadError> {
        let card = self.require();
        let found = cell::param_spans(card, &cell::layout(card).params)
            .0
            .into_iter()
            .find(|p| {
                p.key(card).eq_ignore_ascii_case("imp")
                    && p.particle(card)
                        .is_some_and(|list| param::names_particle(list, particle))
            });
        match found {
            None => Ok(None),
            Some(p) => param::read_importance(card, &p.value_tokens)
                .map(Some)
                .map_err(|e| read_error(card, e)),
        }
    }

    /// The `FILL` / `*FILL` value, single universe or lattice array. An
    /// inline transform carries the star as its `degrees`.
    ///
    /// Shortcuts are expanded the way MCNP 6.2 reads them: `nR` / `R`
    /// repeat the previous universe, `nI` / `I` interpolate, `nM` multiplies.
    /// A `( … )` group applies to the entry just before it (after `nR`, the
    /// last repeated one). Universes keep their sign as written.
    ///
    /// `Err` names what could not be read: an entry count that does not match
    /// the index ranges, an empty range, `nJ` / `nILOG` / bare `M` or a
    /// shortcut right after a group (all fatal in MCNP), and `nI` / `nM` that
    /// do not land on whole universe numbers (MCNP truncates them, so the
    /// shortcut does not mean what it reads as).
    pub fn fill(&self) -> Result<Option<Fill>, ReadError> {
        self.read("fill", |c, p| {
            param::read_fill(c, &p.value_tokens, p.starred)
        })
    }

    /// The `TRCL` / `*TRCL` value. A group of one value is a `TRn` number,
    /// with or without parentheses; an inline transform holds 2, 3, 6, 9, 12
    /// or 13 values, the counts MCNP accepts. `TRCL=5 0 0` is an `Err`: MCNP
    /// reads it as `TR5`, not a displacement.
    pub fn trcl(&self) -> Result<Option<TransformSpec>, ReadError> {
        self.read("trcl", |c, p| {
            param::read_trcl(c, &p.value_tokens, p.starred)
        })
    }

    /// Whether the card reads in full: its layout (id, material, density,
    /// geometry), every geometry reference, and the values of `FILL`, `TRCL`,
    /// `U`, `MAT`, `RHO`, `LAT` and `IMP`. When `false`,
    /// [`Self::diagnostics`] says why.
    pub fn well_formed(&self) -> bool {
        let card = self.require();
        let l = cell::layout(card);
        l.well_formed
            && cell::geometry_problems(card, &l.geometry).is_empty()
            && cell::param_problems(card, &l.params).is_empty()
    }
}

impl<'a> Surface<'a> {
    pub fn id(&self) -> Option<i64> {
        surface::layout(self.require()).id
    }

    /// The surface mnemonic as written: `SO`, `PX`, `RPP`, ...
    pub fn mnemonic(&self) -> Option<&'a str> {
        let card = self.require();
        surface::mnemonic(card, &surface::layout(card))
    }

    /// The coefficients, shortcuts expanded as MCNP reads them on a surface
    /// card (`2R`, `1I`, `2M`; a `J` is 0).
    pub fn coeffs(&self) -> Result<Vec<f64>, ReadError> {
        let card = self.require();
        surface::coeffs(card, &surface::layout(card))
    }

    /// Transform number; negative means a periodic surface.
    pub fn transform(&self) -> Option<i64> {
        surface::layout(self.require()).transform
    }

    /// Leading `*`: a reflective boundary.
    pub fn reflective(&self) -> bool {
        surface::layout(self.require()).reflective
    }

    /// Leading `+`: a white boundary.
    pub fn white(&self) -> bool {
        surface::layout(self.require()).white
    }

    /// Whether the card reads in full: id, mnemonic, at least one
    /// coefficient, and every coefficient readable.
    pub fn well_formed(&self) -> bool {
        let card = self.require();
        let l = surface::layout(card);
        l.well_formed && surface::coeff_problem(card, &l).is_none()
    }
}

impl<'a> Material<'a> {
    fn head(&self) -> DataHead {
        data::head(self.require()).expect("material card has a head")
    }

    pub fn id(&self) -> Option<i64> {
        data::material_id(&self.head())
    }

    /// `(zaid, fraction)` pairs, up to the first keyword. The ZAID keeps its
    /// library suffix; a negative fraction is by weight.
    pub fn entries(&self) -> Vec<(&'a str, f64)> {
        data::material_entries(self.require(), &self.head()).0
    }

    /// The index of the first entry with this ZAID, case ignored: as written
    /// (`"1001.80c"`), or without a library suffix (`"1001"`), which matches
    /// the entry's ZAID whatever its suffix.
    pub fn entry_index(&self, zaid: &str) -> Option<usize> {
        let zaid = zaid.trim();
        let entries = self.entries();
        entries
            .iter()
            .position(|(z, _)| z.eq_ignore_ascii_case(zaid))
            .or_else(|| {
                (!zaid.contains('.')).then(|| {
                    entries
                        .iter()
                        .position(|(z, _)| z.split('.').next() == Some(zaid))
                })?
            })
    }

    /// The keywords after the entries (`NLIB=.80c`, `GAS=1`, ...).
    pub fn keywords(&self) -> Result<Vec<KeywordEntry<'a>>, ReadError> {
        let card = self.require();
        let from = data::material_keywords_start(card, &self.head());
        values::keyword_entries(card, from, &data::MATERIAL_KEYWORDS)
    }

    /// The value of one keyword (`"nlib"`, case ignored), if present.
    pub fn keyword(&self, name: &str) -> Option<Values<'a>> {
        self.keywords()
            .ok()?
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
            .map(|e| e.values)
    }

    /// Whether every entry is a `zaid fraction` pair and every keyword one
    /// MCNP knows, given once.
    pub fn well_formed(&self) -> bool {
        data::material_entries(self.require(), &self.head()).1
    }
}

impl<'a> Transform<'a> {
    fn head(&self) -> DataHead {
        data::head(self.require()).expect("transform card has a head")
    }

    pub fn id(&self) -> Option<i64> {
        data::transform_id(&self.head())
    }

    /// `*TRn`: the rotation entries are angles in degrees.
    pub fn degrees(&self) -> bool {
        self.head().starred
    }

    /// The values after the name, as written: `o1 o2 o3 xx' yx' …`. Read
    /// them with [`Values::expand`] (a `J` is a value left at its default),
    /// or take the transform they define with [`Transform::affine`].
    pub fn values(&self) -> Values<'a> {
        let card = self.require();
        Values::new(card, self.head().values_start, card.tokens().len())
    }

    /// The transform this card defines, built as MCNP builds it: see
    /// [`Affine::from_mcnp`].
    pub fn affine(&self) -> Result<Affine, ReadError> {
        let card = self.require();
        data::transform_affine(card, &self.head())
            .map_err(|(toks, message)| ReadError::new(message, byte_span(card, toks)))
    }

    /// Whether MCNP builds a transform from the card: see
    /// [`Transform::affine`].
    pub fn well_formed(&self) -> bool {
        data::transform_problem(self.require(), &self.head()).is_none()
    }
}

impl<'a> DataCard<'a> {
    fn head(&self) -> Option<DataHead> {
        data::head(self.require())
    }

    /// The card's name as written, id included: `m1`, `F4`, `sdef`.
    pub fn name(&self) -> Option<&'a str> {
        let card = self.require();
        let head = data::head(card)?;
        Some(card.token_text(head.name_tok))
    }

    /// The alphabetic part of the name, as written: `m`, `F`, `sdef`,
    /// `FMESH`. Compare it case-insensitively.
    pub fn mnemonic(&self) -> Option<&'a str> {
        self.name().map(|name| split_name(name).0)
    }

    /// The number at the end of the name: `FMESH14` is `14`, `SDEF` is `None`.
    pub fn number(&self) -> Option<i64> {
        self.head()?.number
    }

    /// The `:particle` designator after the name: `n` in `F4:n`, `n,p` in
    /// `F4:n,p`.
    pub fn particle(&self) -> Option<&'a str> {
        let card = self.require();
        let head = data::head(card)?;
        head.particle_tok.map(|t| card.token_text(t))
    }

    /// A leading `*`: `*TRn` (degrees), `*Fn` (energy-weighted), `*FMESH`.
    pub fn starred(&self) -> bool {
        self.head().is_some_and(|h| h.starred)
    }

    /// The values after the name and `:particle`, as written. Read numeric
    /// lists with [`Values::numbers`]; split keyword cards with
    /// [`DataCard::keyword_entries`].
    pub fn values(&self) -> Values<'a> {
        let card = self.require();
        let start = match self.head() {
            Some(h) => h.values_start,
            None => sig(card, 0).unwrap_or(card.tokens().len()),
        };
        Values::new(card, start, card.tokens().len())
    }

    /// The bins of a tally card (`F1`, `F2`, `F4`, `F6`, `F7`, `F8`, starred
    /// or not), as MCNP makes them: groups scored as one, the `T` bin (one,
    /// last), shortcuts written out, and repeated-structure chains expanded
    /// the way MCNP expands them (see [`TallyBin`]). `Err` for any other
    /// card, `F5` detectors included (their values are coordinates), and for
    /// bins MCNP would reject, pointing at the words at fault.
    pub fn tally_bins(&self) -> Result<Vec<TallyBin>, ReadError> {
        let values = self.values();
        let tally = self
            .head()
            .filter(|h| h.mnemonic == "f")
            .and_then(|h| h.number)
            .filter(|n| matches!(n % 10, 1 | 2 | 4 | 6 | 7 | 8));
        if tally.is_none() {
            return Err(ReadError::new(
                format!(
                    "{} is not a cell or surface tally card",
                    self.name().unwrap_or("this")
                ),
                values.span(),
            ));
        }
        tally::read_bins(self.require(), values.tokens())
    }

    /// Split a keyword card (`FMESH`, `SDEF`, `KCODE`-style, `READ`, ...)
    /// into `keyword [=] values` entries. `keywords` is the card's keyword
    /// set: an identifier in it (case ignored) starts an entry, any other word
    /// is a value, so `GEOM=CYL` reads as keyword `GEOM` with value `CYL`.
    /// Words inside parentheses never start an entry.
    ///
    /// `Err` for a word before the first keyword, or a keyword given twice
    /// (MCNP rejects both).
    pub fn keyword_entries(&self, keywords: &[&str]) -> Result<Vec<KeywordEntry<'a>>, ReadError> {
        values::keyword_entries(self.require(), self.values().tokens().start, keywords)
    }
}
