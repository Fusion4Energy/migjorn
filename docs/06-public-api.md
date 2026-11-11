# 06 — The public API

This is the shape of migjorn's public API (Rust and Python), the reasoning
behind it, how it answers `migjorn-wishlist.md` (the list of changes
`aci_mesh` asked for), and how to move code from the previous API.

The repo's priorities are performance, simplicity and usability, in that
order. In API terms:

- **Performance**: a read costs nothing until it is made. Views are two words
  (`&Model`, slot) and project from the card's tokens on demand; nothing new
  runs at parse except the checks that feed `diagnostics` (and those keep their
  single-pass fast path for plain-number cards). Edits splice one card.
- **Simplicity**: one way to do each thing. One error type for reads, one for
  edits; one entry point per whole-model operation (`renumber(kind, map)`, not
  six methods); one typed `Fill`, not a text form and a typed form.
- **Usability**: values come out the way MCNP reads them (shortcuts expanded,
  transforms built), so callers stop re-implementing MCNP's rules; and the
  same names and shapes in Rust and Python.

## The shape

| Concept | Rust | Python |
|---|---|---|
| Parse | `migjorn::parse(src)`, `Model::parse`, `Model::from_data_cards` | `migjorn.parse`, `Model(text)`, `Model.from_file(path)` (`str` or `PathLike`), `Model.from_data_cards` |
| Emit | `to_source`, `write_source` | `to_source`, `save(path)` |
| Copy | `Model: Clone` | `copy()`, `copy.copy`/`deepcopy`, pickle |
| Look up | `cell(id)`, `surface(id)`, `material(id)`, `transform(id)`, `data_card(name)` | same |
| Walk | `cells()`, `surfaces()`, `materials()`, `transforms()`, `data_cards()` (iterators) | same (lists; `data_cards(mnemonic=)` filters), `num_cells`, … |
| By slot | `cell_at(slot)`, …, `data_card_at(slot)` | — (handles keep their slot) |
| Read a card | views `Cell`, `Surface`, `Material`, `Transform`, `DataCard` (`Copy`) | handles of the same names |
| Edit a card | `cell_mut(id)` / `cell_mut_at(slot)` → `CellMut`, `SurfaceMut`, … | property setters and methods on the handle |
| Cell parameters | `CellMut::{set_param, add_param, remove_param, set_universe, set_lattice, set_importance, set_fill, set_trcl}` | `set_param(key, value)`, …, `cell.universe = 3`, `cell.lattice = 1`, `set_importance("n", 1)`, `cell.fill = …` |
| Material entries | `MaterialMut::{set_fraction, set_zaid, add_entry, remove_entry, set_keyword, remove_keyword}`, `Material::entry_index(zaid)` | same; an entry is an index or a ZAID |
| Data-card values | `DataCardMut::{set_words, set_keyword, remove_keyword}` | `card.words = […]`, `set_keyword(name, value, keywords)`, `remove_keyword` |
| Add | `add_cell`, `add_surface`, `add_material`, `add_transform`, `add_data_card` → the `…Mut` handle; `insert_card_after(slot, kind, text)` | same, each with `after=` (an id, or a data-card handle for `add_data_card`) |
| Remove | `XMut::remove()`, `Model::remove_card(slot)` | `handle.remove()` |
| Replace a card | `XMut::set_text` (re-indexed) | `handle.text = …` |
| Renumber | `renumber(IdKind, \|id\| new_id) -> Vec<Unfollowed>` (a closure) | `renumber(kind, dict)`, `offset(kind, delta)` → `list[str]` |
| Card's own id | `XMut::set_id` (references do not move) | `handle.set_id(n)`; `handle.id = n` raises, naming `renumber` and `set_id` |
| Compose | `validate -> Vec<Problem>`, `universe_ids`, `extract_universe(u)` (`0` = level 0), `extract_cells`, `clear_data_cards` (in place), `merge` | same; `validate()` → `list[Problem]` (`kind`, `id`, `cell`/`surface`/`card`, `message`) |
| Universe structure | `universe_graph() -> UniverseGraph` (`universes`, `cells(u)`, `placements(u)` → `Placement { cell, parent, lattice, transform, trcl }`, `reachable`, `unreachable`, `unread`, `data_cards`) | same; warns when data cards may set `U`/`FILL`/`TRCL`/`LAT` |
| Comments, lines | views' `comments()` (inline `$`), `header()` (`c` lines folded above the card), `line()` (O(1) after the first read following an edit) | `comments`, `header`, `line` properties |
| Geometry tree | `Cell::geometry_expr() -> Expr` | `Cell.geometry_expr` → `Expr` (`kind`, `operands`, `surface`, `facet`, `cell`) |
| Data-card heads | `DataCard::{name, mnemonic, number, particle, starred}` | same properties |
| Value lists | `DataCard::values() -> Values` (`words`, `text`, `numbers()`, `expand()`) | `DataCard.words`, `DataCard.values` |
| Keyword cards | `DataCard::keyword_entries(&[…]) -> Vec<KeywordEntry>` | `keyword_entries([...]) -> list[KeywordEntry]` (`.values`, `.numbers`) |
| Tally bins | `DataCard::tally_bins() -> Result<Vec<TallyBin>>` (`Levels` of `BinRef`, or `Total`; `Display` as MCNP names the bin) | `tally_bins() -> list[TallyBin]` (`.levels`, `.is_total`, `.first`; `str()` as MCNP names the bin) |
| Transforms | `Transform::affine()`, `TransformSpec::affine(&model)`, `Affine::from_mcnp` | `Transform.affine`, `TransformSpec.affine(model)`, `Affine.from_mcnp` |
| `READ` cards | `read_files() -> Vec<ReadFile>` | `read_files() -> list[str]` |
| Errors | `ReadError { message, span }` (reads), `EditError` (edits) | `ReadError(ValueError)`, `ValueError`, `MergeError(ValueError)` |
| Syntax layer | `migjorn::syntax::{Cst, Card, Token, SyntaxKind, Eol}`, `Model::cst()` | — |

In Python, what a card *is* reads as a property (`cell.universe`,
`card.values`, `entry.numbers`), which may raise `ReadError`. What takes
arguments or changes the model is a method. Model-wide collections
(`cells()`, `validate()`) are methods returning fresh lists. Handles compare
equal when they are onto the same card of the same model, and hash that way.

### Views and handles

A **view** (`Cell<'a>`) is a read-only, `Copy` window on one card. A
**handle** (`CellMut<'a>`) borrows the model mutably and edits that card; its
`view()` reads it back. This replaced ~30 slot-addressed `Model::set_*`
methods (`model.set_cell_material(view.slot(), 3)`) with
`model.cell_mut(5)?.set_material(3)`, and made removal a property of the card
(`handle.remove()`) instead of four id-addressed `remove_*` methods plus a
slot-addressed one.

To edit while walking, collect slots first — the borrow checker's rule, made
explicit rather than hidden behind a callback API:

```rust
let slots: Vec<u32> = model.cells().map(|c| c.slot()).collect();
for slot in slots {
    model.cell_mut_at(slot).unwrap().add_param("vol=1")?;
}
```

### Edits refuse what MCNP would reject

An edit that would write something MCNP rejects returns `EditError::Invalid`
(Python: `ValueError`), with a message naming the problem, and changes
nothing:

- `add_cell`, `add_surface`, `insert_card_after` and `set_text` on a cell or
  surface, when the result does not read in full (`Cell::well_formed`), and on
  a material or transform likewise. `add_cell("garbage")` used to succeed
  with `id=None`.
- `set_coeffs`, when the count is not one MCNP takes for the mnemonic. The
  table was measured on MCNP 6.2 (`03-mcnp-reference.md`, "Surface
  coefficient counts"). The same check is a parse diagnostic, so
  `Surface::well_formed` reports `1 SO 5 6`.
- `add_param` (and the setters that add a parameter), when the cell already
  has it, or a data card gives it for every cell. Both are fatal in MCNP.
- `set_density` on a void cell: "cell 3 is void, so it has no density: set its
  material first".

Removing a parameter, a material entry or a keyword never leaves a
continuation line of blanks behind, since MCNP would read that line as the end
of the block. A `&` that continued onto the removed line goes with it.

### Editing every kind of card

Cells, surfaces and transforms had typed setters already. Materials and
generic data cards now edit value by value as well, and none of these edits
touches the rest of the card's text:

```python
mat = model.material(1)
mat.set_fraction("92235", 0.05)        # by ZAID (suffix optional) or index
mat.add_entry("8016.80c", 2.0)
mat.set_keyword("nlib", "80c")

model.data_card("e4").words = [1e-6, "9log", 20]
keys = ["pos", "erg", "par"]
model.data_card("sdef").set_keyword("erg", 14.1, keys)

cell = model.cell(10)
cell.universe = 2
cell.set_importance("n", 1)
cell.set_param("vol", 523.6)           # added when absent
```

`set_param` sets a parameter whether or not the cell has it, so the
`set_param`-then-`add_param` dance is gone. `add_param` adds raw text, and
refuses a duplicate.

### Getters: `Option` vs `Result`

A field every well-formed card has (a cell's id, material, density) is an
`Option`: `None` means the card is malformed, which `well_formed()` and
`diagnostics()` report. A value that may legitimately be absent *and* may be
unreadable is `Result<Option<T>, ReadError>`: `Ok(None)` absent, `Err` present
but unreadable (`universe`, `lattice`, `importance`, `fill`, `trcl`,
`material_override`, `density_override`). Values that are always there but
can be unreadable are `Result<T, ReadError>` (`Surface::coeffs`,
`Transform::affine`, `geometry_expr`). Before, `universe()` returned `None`
for both "absent" and "unreadable", which made a typo look like level 0.

`ReadError::span` is a byte range in the card's text, so
`&view.text()[e.span]` is what to underline; `Cell::diagnostics()` reports the
same span. It replaces `GeometryError` and the `String` errors of
`fill_spec`/`trcl`.

### Values read the way MCNP reads them

`Values` expands MCNP's shortcuts with the semantics measured on MCNP 6.2 and
6.3 (`03-mcnp-reference.md`, "Value lists"), including the integer-copy quirk
after a fractional `xM`. Surfaces expand them too, since MCNP does; a
coefficient list with shortcuts is no longer "not well formed".

`Affine` is the transform a `TRn`, a `TRCL` or a `FILL` group defines:
`main = rotation · aux + translation`, column k of `rotation` = auxiliary axis
k. `Affine::from_mcnp` implements every rule in `03-mcnp-reference.md`,
"Transforms", each measured on MCNP: defaults, degrees, 6-value cross product,
MCNP's own one-vector completion, MCNP's renormalization, reflections, and
`m = −1`. It is not called "rigid": MCNP accepts reflections and production
models use them (`big.mcnp`'s `TR627`). Composition (`then`), `inverse`,
`apply`, `apply_inverse` and `rotate` make it self-contained.

`TransformSpec::Inline` carries the `*` of `*TRCL` / `*FILL` as `degrees`, so a
spec resolves without its cell (`spec.affine(&model)`); `Fill` is one typed
enum (single universe or lattice array) used for both reading and writing
(`CellMut::set_fill(Some(&fill))`).

## The wishlist, item by item

1. **Data-card head accessors** — done: `DataCard::mnemonic` (as written;
   compare case-insensitively; Python lowercases), `number`, `particle`
   (borrowed), `starred`, and `values()` instead of a raw `values_start`
   token index (its `tokens()` is the range, for edits).
2. **Keyword splitting** — done: `DataCard::keyword_entries(&keywords)`. An
   entry carries the keyword's index in the caller's list (for `match`), the
   name as written, the keyword token, and a `Values` (token range, words,
   text, expansion) rather than a `Vec<usize>`. Duplicate keywords and words
   before the first keyword are errors (checked on `FMESH`).
3. **Value expansion** — done, generalized: `Values::numbers()` (a `J` is an
   error) and `Values::expand()` (`None` per `J`) on any data card, keyword
   entry, `TRn` and surface. All the open questions were settled on MCNP:
   fractional `xM` works in real lists; `nLOG` and `nILOG` both exist, a bare
   `ILOG` is zero interpolates and a bare `LOG` is fatal; and one quirk was
   found and reproduced (`4 1.5M 1I 30` is `4 6 17 30`).
4. **`TRn` as a transform** — done as `Affine` (see above). The two open
   points were settled on MCNP: a 3-value rotation is completed by MCNP with a
   rule now reproduced exactly (to 2e-6), and reflections are accepted (so
   they are kept, not rejected). The 1e-3 orthonormality tolerance in the
   manual does not exist in 6.2/6.3: MCNP renormalizes any matrix (it only
   warns past 2e-6); migjorn reproduces its renormalization.
5. **`READ FILE=`** — listing done (`Model::read_files`), in any block; READ
   cards in the cell/surface blocks are no longer reported as malformed cells.
   Following them is a recommendation below.

What `aci_mesh` can drop: `mcnp_input::entries` (→ `keyword_entries`),
`mcnp_input::expand` (→ `Values::numbers`; note its `1.5M` then `I` case was
not MCNP's), and `Transform::from_mcnp` (→ `Transform::affine`, then convert
`rotation`/`translation` — same column convention; `aci_mesh` rejected 3-value
rotations and reflections, migjorn builds both as MCNP does).

## Migrating from the previous API

| Before | Now |
|---|---|
| `CellView`, `SurfaceView`, `MaterialView`, `TransformView`, `DataCardView` | `Cell`, `Surface`, `Material`, `Transform`, `DataCard` |
| `model.set_cell_material(slot, m)` and the other ~30 `set_*` | `model.cell_mut(id)?.set_material(m)` / `cell_mut_at(slot)` |
| `model.remove_cell(id)` (and surface/material/transform), `remove_data_card(slot)` | `model.cell_mut(id).map(\|c\| c.remove())`, `model.remove_card(slot)` |
| `add_cell` etc. returning a slot | return the `…Mut` handle (`.slot()` for the slot) |
| `add_cell_after(id, text)` | `insert_card_after(anchor_slot, CardKind::Cell, text)` |
| `set_data_card_text(slot, t)` | `handle.set_text(t)` (any content card, re-indexed) |
| `append_cell_comment` / `append_inline_comment` | `handle.append_comment` |
| `try_for_each_cell_mut` / `CellHandle` | collect slots, then `cell_mut_at` |
| `renumber_cells(f)` … `renumber_tallies(f)`, `offset_cells/surfaces(d)` | `renumber(IdKind::Cell, f)` …, `renumber(kind, \|i\| i + d)` |
| `extract_level0()` | `extract_universe(0)` |
| `clear_data_cards()` (copy) / `clear_data_cards_in_place()` | `clear_data_cards()` (in place; clone first for a copy) |
| `num_cells()` … `num_transforms()` | `cells().count()` … (Python keeps `num_*`) |
| `cell_data_cards()` | `cell_parameter_cards()` |
| `CellView::fill() -> Option<Fill>` (text) and `fill_spec() -> Option<Result<(FillSpec, bool), String>>` | `Cell::fill() -> Result<Option<Fill>, ReadError>` |
| `trcl() -> Option<Result<(TransformSpec, bool), String>>` | `trcl() -> Result<Option<TransformSpec>, ReadError>`; the star is `Inline { degrees }` |
| `TransformSpec::Inline(values)` | `TransformSpec::Inline { values, degrees }` |
| `set_fill(slot, &Fill::new(2).with_transform("(30)").starred(b))`, `remove_fill` | `set_fill(Some(&Fill::Single { universe: 2, transform: Some(TransformSpec::Number(30)) }))`, `set_fill(None)`; also `set_trcl` |
| `universe()`, `lattice()`, `importance()`, `material_override()`, `density_override()` → `Option` | `Result<Option<_>, ReadError>` |
| `geometry_expr() -> Result<Expr, GeometryError>` | `Result<Expr, ReadError>` (slice `text()[span]` for the old `.text`) |
| `SurfaceView::kind()` | `Surface::mnemonic()` |
| `SurfaceView::coeffs() -> Vec<f64>` (stops at a shortcut) | `Surface::coeffs() -> Result<Vec<f64>, ReadError>` (shortcuts expanded) |
| `TransformView::coeffs()`, `displacement()`, `set_transform_coeffs` | `Transform::values()`, `affine()?.translation`, `TransformMut::set_values` |
| `MaterialView::entries() -> Vec<(String, f64)>` | `Material::entries() -> Vec<(&str, f64)>`, plus `keywords()` / `keyword(name)` |
| `DataCardView::particle() -> Option<String>` | `DataCard::particle() -> Option<&str>` |
| `EditError` (`Copy`, three variants) | `EditError` (`Clone`, plus `Invalid(String)`) |
| `CellMut::set_param -> Result<bool>` (`false` when absent) | `-> Result<()>`, adding the parameter when absent |
| `add_param` appending a duplicate | `EditError::Invalid` (as for a parameter a data card gives) |
| `set_coeffs` writing any count; `add_*` / `set_text` writing an unreadable card | `EditError::Invalid`, nothing changed |
| `migjorn::{Cst, Card, Token, SyntaxKind, Eol}` | `migjorn::syntax::…` (`CardKind` stays at the top) |

Python, this release: `handle.id = n` → `handle.set_id(n)` (or
`model.renumber`); `set_param` returns `None` and adds a missing parameter;
`DataCard.values()` → `DataCard.values`, `KeywordEntry.values()` /
`numbers()` → `.values` / `.numbers`; `validate()` returns `Problem` objects
(`str(p)` is the old message); `next(d for d in model.data_cards() if
d.mnemonic == "fmesh")` → `model.data_card("fmesh14")` or
`model.data_cards("fmesh")`.

Python, the previous release: `remove_cell(id)` etc. → `model.cell(id).remove()`;
`renumber_cells(d)` → `renumber("cell", d)`; `offset_surfaces(n)` →
`offset("surface", n)`; `extract_level0()` → `extract_universe(0)`;
`clear_data_cards()` now clears in place (was a copy) and
`clear_data_cards_in_place()` is gone; `Surface.kind` → `Surface.mnemonic`;
`Transform.coeffs` / `displacement` → `Transform.values` / `affine.translation`;
`Cell.fill` returns the typed `Fill` and is assignable (`set_fill` /
`remove_fill` are gone); `Cell.universe` and friends raise `ReadError` when
unreadable.

## Recommendations (not done here)

- **Release as 0.4.0.** Every downstream crate breaks. Note the workspace says
  `0.1.0` while the dependents pin `0.3.15` from crates.io: the version in
  `Cargo.toml` should be brought in line before publishing.
- **Port the dependents**: `aci_mesh` (see above), `llevant` (its
  `transform::from_mcnp` differs from MCNP: it renormalizes with a polar
  decomposition rather than MCNP's rule, and rejects transforms of 0–2 values
  and one-vector (6-value) ones, which MCNP accepts; `TransformSpec::affine`
  fixes both. Its `Affine` maps main → auxiliary, so use `affine.inverse()`), `gitronics` (renames only), and
  the Python users (`F4Enix`, `RadModeling`).
- **`LIKE n BUT` resolution**: `llevant` walks the `LIKE` chain to find a
  cell's effective `U`, `FILL`, `TRCL`, `IMP`, material and density. That is
  MCNP semantics every geometry consumer needs; a `Cell::resolved()` (or
  `Model::effective_params(id)`) returning the merged values belongs in
  migjorn.
- **Following `READ`**: an opt-in `Model::parse_with_reads(path)` that loads
  the files as their own models and keeps them separate (one `Model` per file,
  with the `READ` card as the link), so editing and `save` stay per file and
  the losslessness promise holds for each.
- **Built-in keyword sets**: `keyword_entries`, `set_keyword` and
  `remove_keyword` take the card's keyword set from the caller. Tables for
  `SDEF`, `FMESH`, `KCODE` and `PTRAC`, measured on MCNP, would make the
  argument optional.
- **A transform diagnostic**: MCNP warns when a rotation's non-orthogonality
  exceeds 2e-6. migjorn renormalizes like MCNP but does not warn; a warning
  past 1e-4 (where renormalization moves surfaces by more than a micron per
  centimetre) would surface sloppy cosines without the noise of MCNP's
  threshold (49 of `big.mcnp`'s 302 transforms are between 1e-6 and 1e-5).
