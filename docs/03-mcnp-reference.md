# 03 — MCNP Input Format: the subset we handle, and the gotchas

This is a practical reference for the format, oriented at what the parser must
get right for losslessness and correct typed projection. It is not the full MCNP
manual. When in doubt, **preserve bytes and record a diagnostic** rather than
guess.

## File structure

```
[MESSAGE block]          (optional; ends at the first blank line)
[blank line]             (only if a MESSAGE block was present)
Title card               (exactly one line — free text)
Cell cards               \
[blank line delimiter]    |
Surface cards             > the three "blocks"
[blank line delimiter]    |
Data cards               /
[optional trailing junk] (anything after the data block)
```

Blocks are separated by a **blank line** (a line that is empty or all
whitespace). This delimiter is load-bearing and must be preserved exactly.

### Gotchas
- The **title** is whatever is on the first card line (after an optional MESSAGE
  block). It can look like anything — including starting with `c` (see
  `title_like_comment`). Do not treat it as a comment.
- A **MESSAGE block** begins with `MESSAGE:` and runs to the first blank line. It
  precedes the title. Rare, but must round-trip.
- Trailing content after the data block (e.g. a second blank line then notes)
  must be preserved verbatim.

## Comments

- **Full-line comment**: a line whose first non-blank character is `c` or `C`
  followed by whitespace or end-of-line. Columns matter loosely (`c` in cols
  1–5); we treat "first non-blank is c/C then space/EOL" as the rule. The whole
  line is a comment.
- **Inline comment**: `$` to end of line — anywhere. Everything from `$` onward
  (including the `$`) is comment trivia attached to the current card.
- Comments are trivia tokens: preserved, never dropped, attached to the card
  they sit on/within.

## Continuations (two independent mechanisms)

A card may span multiple physical lines by either:
1. **Trailing `&`**: a line ending in `&` (before any inline comment) continues
   on the next line.
2. **Blank-column indent**: a line whose first 5 columns are blank continues the
   previous card.

Both appear in real files, sometimes mixed. A comment line (`c ...`) may be
"absorbed" between continuation lines and belongs to the card. Losslessness
means the exact `&`, the exact indentation, and any interleaved comment lines
are all preserved.

## Cell cards

```
<id> <mat> [<density>] <geometry> [params...]      $ inline comment
<id> LIKE <n> BUT <params...>
```
- `id`: positive integer.
- `mat`: material number; `0` means **void** (and then there is **no density**).
- `density`: present only when `mat != 0`. Positive = atom density (atoms/b·cm),
  negative = mass density (g/cm³). It is a float (`-1.0`, `9.81e-1`).
- `geometry`: a boolean region expression (below). Runs until the first
  parameter keyword.
- `params`: `keyword[:particle][=]value` entries — `imp:n=1`, `imp:p=0`, `vol=3`,
  `u=5`, `fill=7 (…)`, `*fill=…`, `trcl=4`, `*trcl=(…)`, `ext:n=0.7`, `pwt=-1`,
  `lat=1`, … A keyword may carry a `*` prefix and a `:particle` designator.
- `LIKE n BUT`: a cell defined as a delta from base cell `n`. No material field,
  no geometry; the only reference is the base cell `n`.

### Geometry expression grammar (MCNP operator precedence)
```
union        := intersection (':' intersection)*        # : is union
intersection := factor (factor)*                        # juxtaposition = AND
factor       := '#' '(' union ')'                       # complement of a region
              | '#' NUMBER                               # complement of a cell
              | '(' union ')'
              | signed-surface                           # e.g. -3, +5, 3
```
- Complement `#` binds tightest, then intersection (space), then union `:`.
- A signed surface: `-n` selects the negative sense, `n` the positive.
- `#n` is a **cell** reference (complement of cell n); `#(...)` complements a
  region whose interior numbers are **surface** references. The distinction
  (a `NUMBER` right after `#` is a cell, else a surface) is essential for
  renumbering — cell renumber must touch `#n` but not surfaces, and vice versa.
- `Cell::geometry_expr()` reads this grammar into an `Expr` tree. It is an
  `Err` exactly when the geometry has a diagnostic: unbalanced parentheses, a
  `:` with nothing on one side, an empty `()`, a `#` with no cell number or
  `(` after it, a bad reference, or nesting past 256 levels.

## Surface cards

```
[*|+]<id> [<transform>] <mnemonic> <coeffs...>         $ inline comment
```
- Leading `*` = **reflective** boundary; leading `+` = **white** boundary.
  These prefixes are attached to the id and must be preserved (renumbering a
  `+n` white surface keeps the `+`).
- Optional **transform** number before the mnemonic. Negative = **periodic**
  (references a partner surface); sign preserved on renumber.
- `mnemonic`: `PX PY PZ P SO S SX SY SZ CX CY CZ C/X C/Y C/Z KX KY KZ K/X…
  SQ GQ TX TY TZ`, plus **macrobodies** `BOX RPP SPH RCC RHP HEX REC TRC ELL
  WED ARB`.
- `coeffs`: floats, shortcuts allowed (see "Value lists"). Macrobodies have
  many; often continued across lines.

### Surface coefficient counts

Measured on MCNP 6.2 (input-only runs, `mcnp6 ix`) for every mnemonic and every
count from 0 to 34: any count outside this table is a fatal "number of entries
is incorrect". The count is taken after shortcut expansion.
`Surface::well_formed` and the parse diagnostics check it, and `set_coeffs` /
`add_surface` / `set_text` refuse a count outside it.

| Mnemonic | Counts |
|---|---|
| `PX PY PZ SO CX CY CZ` | 1 |
| `SX SY SZ` | 2 |
| `C/X C/Y C/Z` | 3 |
| `S` | 4 |
| `P` | 4 or more (MCNP checks no count; 9 is three points) |
| `KX KY KZ` | 2 or 3 |
| `K/X K/Y K/Z` | 4 or 5 |
| `X Y Z` | 2, 4 or 6 |
| `TX TY TZ`, `RPP` | 6 |
| `SQ GQ` | 10 |
| `SPH` | 1 or 4 |
| `RCC ELL` | 7 |
| `TRC` | 8 |
| `BOX` | 9 or 12 |
| `REC` | 10 or 12 |
| `RHP HEX` | 7 to 15 |
| `WED` | 12 |
| `ARB` | 30 |

Two gotchas from the measurement. `SPH` with 1 value and `RHP` with 8 values
pass the count check, and other checks may still reject the values. A card
line longer than 128 columns makes MCNP 6.2 crash ("bad trouble in subroutine
exemes") before any count check, so long lists must be continued.

## Data cards (typed ones)

- **`Mn`** material: `Mn <zaid> <frac> <zaid> <frac> … [keyword=value …]`.
  ZAID may carry a library suffix (`1001.31c`). Fraction sign: positive =
  atomic, negative = weight. The entries end at the first keyword (`GAS`,
  `ESTEP`, `HSTEP`, `NLIB`, `PLIB`, `PNLIB`, `ELIB`, `HLIB`, `ALIB`, `SLIB`,
  `TLIB`, `DLIB`, `COND`, `REFI`, `REFC`, `REFS`): `Material::entries` and
  `Material::keywords`. `Mn` appears in cell material fields; renumbering
  materials touches both.
- **`MTn` / `MXn`**: reference material `n` (thermal scattering / cross-section
  swap). Renumber materials must follow these.
- **`TRn` / `*TRn`** transform: `TRn o1 o2 o3 [rotation…] [m]`. `*TRn` = rotation
  entries are angles in degrees. Referenced by surface transform fields,
  `trcl=`, and single-number `fill= u (n)` groups. `Transform::affine` builds
  the transform as MCNP does; see "Transforms" below.
- **`Fn` tallies** and companions (`FCn FMn FSn En Tn Cn SDn DEn DFn …`): the
  trailing digits are the tally number; the last digit gives the type
  (`1,2`→surface bins; `4,6,7,8`→cell bins; `5`→point detector).
  `renumber(IdKind::Tally, …)` rewrites the tally cards' own ids;
  `renumber(IdKind::Cell / Surface, …)` rewrite the bins of `F1`/`F2`
  (surfaces, macrobody facets like `470.1` included) and `F4`/`F6`/`F7`/`F8`
  (cells, including `1<2[0 0 0]` chains).
- **References on other data cards.** Every card below was checked on MCNP
  6.2: an undefined id in it is fatal, except where noted.

  | Card | Ids |
  |------|-----|
  | `CFn` / `SFn` / `FSn` | cells / surfaces / signed surfaces |
  | `FMn` | the material `m` of each `(c m …)` set; every `mi` of an attenuator set `(c -1 m1 px1 m2 px2 …)` |
  | `FUn` | cells, when `FTn` has `ICD` (not checked by MCNP) |
  | `FMESHn` | `TR=` transform (not checked: an undefined one zeroes the mesh) |
  | `SDEF` | `CEL=`, `CCC=` cells, `SUR=` surface, `TR=` transform; or `dN` / `fVAR dN`, a distribution of them |
  | `SIn` / `DSn` | ids when a source keyword names the distribution (`L`, `H` or no option); `S` and `DS Q` list distributions that inherit it; cell paths `c1:c2(i j k):c3` (lattice indices skipped) |
  | `SSR` / `SSW` | `OLD=` / `NEW=` surfaces, `CEL=` cells, `TR=`; `SSW s1 s2 (c1 c2)` signed surfaces and their cells |
  | `PTRAC` | `CELL=`, `SURFACE=`, `TALLY=` |
  | `PERTn` | `CELL=` cells, `MAT=` materials |
  | `WWG` / `TALNP` / `HISTP` | tally then cell / tallies (not checked) / cells after `-lhist` |
  | `U` / `FILL` / `TRCL` data cards | one entry per cell: universes (`U` defines them), a `(n)` after a `FILL` entry a transform |
  | vertical format | a row with one value more than the `#` header has columns starts with its cell id (surface id under `AREA`); `U`/`FILL`/`TRCL` columns as above |

  Id `0` names nothing (void, no universe, no transform) and is never
  rewritten. Among ids, `nR` and `nJ` need nothing and `nI` is kept when the
  map keeps it evenly spaced, or written out; `xM` and `nLOG` stand for ids
  no map can carry, so `renumber` returns them as not followed, with a `T`
  source distribution, a keyword card that cannot be split, and a
  vertical-format row whose width matches neither form. `EMBED`, `TMESH` and
  the tally numbers inside `FT PHL` are not read.

  Data cards that hold one entry per cell (`IMP`, `VOL`, `PWT`, `EXT`, `FCL`,
  `WWN`, `DXC`, `NONU`, `PDn`, `TMP`, `U`, `FILL`, `TRCL`, `LAT`, `ELPT`,
  `COSY`, `BFLCL`, `UNC`) or per surface (`AREA`), and vertical-format rows,
  are positional. Removing a cell or surface removes its entry: a repeat
  count drops by one (`1 3R` → `1 2R`), an entry an interpolation or an `xM`
  depends on is written out, and a vertical row led by the cell's id goes
  wherever it is. MCNP accepts a list shorter than the cells for some of
  these (`VOL`, `U`; not `IMP`), so a list that ends before the cell is left
  alone. Adding a cell does not touch them (MCNP reads a `J` in `IMP` as
  zero importance, so there is no neutral value to insert):
  `Model::per_cell_cards` / `per_surface_cards` list them, and Python's
  `add_cell` / `add_surface` warn with their names.
- **`READ FILE=`** cards may sit in any block. `Model::read_files` lists them;
  migjorn does not follow them, so cards in those files are not in the model.
  A `READ` card in the cell or surface block is not reported as a malformed
  cell or surface, and `cells()` / `surfaces()` skip it.

Every data card has a head: `[*]name[:particle]`, the name being a mnemonic
and an optional number (`FMESH14:n`, `*F4:n,p`, `SDEF`): `DataCard::mnemonic`,
`number`, `particle`, `starred`. The words after it are `DataCard::values`, a
value list (below). Keyword cards (`FMESH`, `SDEF`, `KCODE`-style, `READ`,
...) are lists of `keyword [=] values`: `DataCard::keyword_entries` splits them
given the card's keyword set, since a value can be a word too (`GEOM=CYL`,
`OUT=IJ`) and so a keyword cannot be told from a value without it. The `=` is
optional (`IMESH 10` is `IMESH=10`), keywords are case-insensitive, words in
parentheses never start an entry, and a keyword given twice or a value before
the first keyword is an error (MCNP rejects both, checked on `FMESH`).

Everything else (`sdef`, `mode`, `nps`, `kcode`, `si/sp/sb`, `print`, `rand`,
`fmesh`, …) is lexed and round-tripped generically and scanned generically by
renumber where relevant; reading its meaning is the caller's, through the
value lists and keyword entries above.

## Value lists and shortcuts

Value lists use shorthand that expands positionally. For **losslessness** the
tokens are kept verbatim in the source; readers expand a copy on demand
(`Values::numbers` / `Values::expand`). The rules below were established by
running MCNP 6.2 and 6.3 on `E4` (energy bins), `T4` (time bins, which may be
negative) and `VOL` (any values, `J` allowed) cards and reading back the
printed values; both versions agree on every case.

- `nR` / `R` — repeat the previous value n (1) times. `0R` is allowed.
- `nI` / `I` — n (1) linear interpolates before the next value.
- `nILOG` / `nLOG` — n log interpolates; a bare `ILOG` is **zero** interpolates
  (unlike `I`), and a bare `LOG` is fatal. Both ends must be nonzero and of the
  same sign (`-100 1LOG -1` gives `-10`).
- `xM` — the previous value times x, any real x (`1E1M`, `-2M`, `1.5M`).
- `nJ` / `J` — n (1) values left at their default. A `J` may start a list.
- A count is digits only (`2.5R`, `1.0E0I` are fatal). A shortcut cannot start a
  list, follow a `J`, or follow an interpolation shortcut (all fatal). An
  interpolation with nothing after it is silently dropped by MCNP; migjorn
  reports it.
- **The quirk**: MCNP carries an integer copy of the previous value, which
  `xM` updates only for a whole x (and `nR` leaves alone). A linear `nI` starts
  from that integer copy when it and the next value are whole and their gap
  divides evenly by n + 1, and from the real value otherwise. The two only
  differ after a fractional `xM`: `4 1.5M 1I 30` is `4 6 17 30` (from 4), but
  `4 1.5M 1I 31` is `4 6 18.5 31` (from 6). Whole-ness is by value (`30.0`,
  `3E1` count). Log interpolation always starts from the real value. migjorn
  reproduces this.

Where they apply:
- **Surface coefficients** (`Surface::coeffs`): MCNP expands shortcuts on
  surface cards (`1 S 0 2R 5` is a sphere at the origin; the entry count it
  checks is the expanded one). A `J` is 0. Editing one coefficient of a list
  with shortcuts rewrites the list in full.
- **`TRn` values**: expanded the same way. A `J` leaves the entry at its
  default (0 for the displacement, the identity's entry for a rotation entry,
  1 for `m`; checked: `TR1 o 3J 0 0 -1 0 1 0` has x' = (1, 0, 0)). Trailing
  jumps are values left off. `TR1 0 0 0 1 0 0 2J 0 0 1` is fatal because it has
  11 values, not because of the jump.
- **Lattice fill arrays** (`Cell::fill`): an integer list, where MCNP's integer
  arithmetic shows directly: `nR` / `R` repeat the previous universe, `nI` /
  `I` interpolate, `nM` multiplies, but `1 1I 2` gives `1 1 2`, `2 1I 1` gives
  `2 2 1` and `4 0.5M` gives `4`, so `nI` / `nM` are expanded only when the
  result is exact, and are an `Err` otherwise. `nJ`, `nILOG`, a bare `M`, and
  any shortcut directly after a `(…)` group are fatal in MCNP and an `Err`
  here. A group may follow a universe, `nR` (it applies to the last repeated
  entry), `nM`, or the universe that ends an `nI`; directly after `nI` it is
  fatal.
- Inline transforms in `TRCL=( … )` and fill groups are read as plain numbers.

## Transforms

`Affine::from_mcnp` (behind `Transform::affine` and `TransformSpec::affine`)
builds the map `main = R · aux + o` as MCNP does. Each rule was checked
against MCNP 6.2 and 6.3 by measuring where MCNP places transformed planes:
a `PX`/`PY`/`PZ` in the transform's frame, pencil beams from the origin along
±x, ±y, ±z, and an `F4` tally with `SD=1` giving the distance to the plane to
6 digits. Six beams recover a plane's normal and offset; three planes (and the
same planes at offset 1, for the scale) recover the whole map.

- **Layout**: `o1 o2 o3  xx' yx' zx'  xy' yy' zy'  xz' yz' zz'  m`. MCNP
  accepts 0, 1, 2, 3, 6, 9, 12 or 13 values; displacement entries left off are
  0 and no rotation is the identity.
- **Columns**: `xx' yx' zx'` is the auxiliary x' axis in main coordinates,
  i.e. column 0 of R.
- **`*TRn`**: rotation entries are angles; MCNP takes their cosine (migjorn
  makes multiples of 90° exact).
- **Two vectors** (6 rotation values): z' = x' × y'.
- **One vector** (3 rotation values): MCNP completes the frame. With
  `k = (argmax |x'ᵢ| + 2) mod 3`, y' is the unit vector normal to x' whose
  component k is 0.0637922 (a literal in the MCNP 6.2 and 6.3 executables), on
  the side where z' = x' × y' has a positive component k. Verified on 13
  directions to the probe's precision (2e-6).
- **Renormalization**: a matrix that is not quite orthonormal is
  renormalized: each axis (column) is normalized, then the rows are
  Gram–Schmidt orthonormalized in x, y, z order. This matches 35 measured
  cases with errors up to 0.3 to 3e-6, including the realistic ones (`0.7071`,
  `0.86603`, even `0.7 0.7`), and it explains why an error in `yx'`, `zx'` or
  `zy'` alone changes nothing. MCNP warns ("non-orthogonality of surface
  transformation > 2.e-6") but does not stop, even at 0.3. Outside the
  realistic range MCNP is irregular: a near-identity matrix with a 2e-3 error
  in its upper triangle is used as written (not orthonormal), an exact
  rotation by 1e-3 rad is snapped to the identity, and a 6-value card with a
  6e-3 orthogonality error lands 6e-4 away from the model. The reference
  models' worst error is 8e-6.
- **Reflections**: a matrix with determinant −1 is used as written (and real
  models have them, e.g. `big.mcnp`'s `TR627`). `Affine::is_reflection`.
- **`m = −1`**: `o` is the main origin in auxiliary coordinates:
  `main = R · (aux − o)`.

## Typed cell parameter values

`Cell` reads these parameters as typed values: `Ok(None)` when absent, `Err`
when present but unreadable, which also makes `well_formed()` false and
records a diagnostic naming the cell (`Cell::diagnostics()` recomputes them
for one card):

| Parameter | Getter | Accepted |
|---|---|---|
| `FILL` / `*FILL` | `fill()` | `u`, `u (n)`, `u (dx dy dz …)`, or `i1:i2 j1:j2 k1:k2` ranges then one entry per element |
| `TRCL` / `*TRCL` | `trcl()` | `n`, `(n)`, `(dx dy dz …)` |
| `U` | `universe()` | one integer, sign kept |
| `MAT` / `RHO` | `material_override()` / `density_override()` | integer ≥ 0 / one float |
| `LAT` | `lattice()` | `0`, `1` or `2` |
| `IMP:p[,q…]` | `importance(p)` | one float ≥ 0; the first `IMP` naming `p` |

The star of `*FILL` / `*TRCL` is carried by each inline transform
(`TransformSpec::Inline { degrees }`), so a spec resolves on its own.

MCNP accepts a transform of 3, 6, 9, 12 or 13 values (displacement, then a
rotation as one vector, two vectors or in full, then `M`); any other count is a
fatal "surface transformation is incorrectly defined". A `TRn` card may also
have 0, 1 or 2 values (the rest of the displacement defaults to 0), and an
inline transform 2 (one value is a `TRn` number). `TRCL=5 0 0` is read by MCNP
as `TR5`, so an unparenthesised list is an `Err`.

A repeated `IMP` particle is fatal in MCNP ("have more than one imp entries
on cell line", also when `imp:n,p` and `imp:n` share `n`) and reported. So is
a parameter given both on a cell and by a data card ("data symbol imp:n is
used more than once"; the same for `U`). `CellMut::add_param`, `set_param`,
`set_importance`, `set_universe`, `set_lattice`, `set_fill` and `set_trcl`
therefore refuse to add a parameter that the cell already has, or that a data
card gives (vertical-format columns included). A repeated `VOL` is accepted
by MCNP, but `add_param` refuses it anyway: the getters read only the first. MCNP silently uses the
first of two `U`, `FILL` or `TRCL` parameters, as the getters do, so those are
not reported. `Model::cell_parameter_cards()` lists the data cards (`IMP`, `U`,
`FILL`, `TRCL`, `LAT`, vertical format, `READ`) that the getters do not read,
so a caller can warn that they may not be what MCNP uses. A negative universe
in a `FILL` is kept as written; MCNP rejects it in an array ("universe -1 ...
has no cells") and crashes on `FILL=-1`.

## Numbers and whitespace

- Integers and floats in the usual forms, including `1e-3`, `1.5E+2`, leading
  `+`/`-`. A number may be immediately followed by a `:` or `(` with no space.
- Whitespace is significant only as a token separator; the *exact* run is
  preserved (we never renormalize spacing on an untouched card).
- Tabs may appear; preserve them.

## Recoverability expectations

Given malformed input the parser must, without panicking:
- unbalanced parens, dangling operators, a geometry number that is not a
  surface reference (`-1.0`, `1e3`; facets `470.1`–`470.9` are fine) →
  geometry marked not-well-formed, bytes preserved, diagnostic recorded;
- non-numeric where a number is expected → that field not-well-formed, bytes
  preserved;
- too few/many surface coefficients → surface not-well-formed;
- and still round-trip the whole file byte-for-byte.

See `tests/corpus/malformed_recoverable.mcnp`.
