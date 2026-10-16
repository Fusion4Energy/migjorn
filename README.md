# Migjorn

<p align="center">
  <img src="assets/logo.png" alt="Migjorn logo" width="200">
</p>

A fast, **lossless**, general-purpose MCNP input parser in Rust, with Python
bindings.

- **Lossless** — parse → edit → re-emit reproduces the input byte-for-byte
  except where you changed it (comments, spacing, and continuations are all
  preserved).
- **Fast** — a custom flat-arena syntax tree; the ~380 MB / ~1.09 M-card
  reference model parses in about a second, and edits, renumbering, and
  emission all stay sub-second — most well under a millisecond (see
  `docs/04-performance-budget.md`).
- **General-purpose** — typed views of cells (with geometry expressions),
  surfaces, transforms, materials, and every other data card (head, value
  lists, keyword entries).
- **MCNP-faithful** — values are read the way MCNP reads them: shortcuts
  (`2R`, `3I`, `1.5M`, `2ILOG`, `J`) are expanded and transforms (`TRn`,
  `TRCL`, `FILL`) are built into an affine map with MCNP's conventions, each
  rule checked by running MCNP 6.2 and 6.3.
- **Editable** — whole-geometry renumbering updates definitions *and* every
  reference (signed surfaces, `#n` complements, `LIKE n`) consistently.
- **Recoverable** — never panics on malformed input; collects diagnostics.

## Workspace

| Crate | Purpose |
|---|---|
| `migjorn-syntax` | Lexer + lossless concrete syntax tree (CST) + edit overlay |
| `migjorn` | Typed AST (`Model`, `Cell`, `Surface`, …) + renumbering |
| `migjorn-py` | Python bindings (PyO3 + maturin, `abi3` wheels) |

## Rust

```rust
use migjorn::IdKind;

let mut model = migjorn::parse(&std::fs::read_to_string("model.mcnp")?);
for s in model.surfaces() {
    println!("{:?} {:?} {:?}", s.id(), s.mnemonic(), s.coeffs()?);
}
let tr = model.transform(5).unwrap().affine()?; // as MCNP builds it
println!("TR5 moves the origin to {:?}", tr.apply([0.0; 3]));

model.cell_mut(10).unwrap().set_material(3)?; // edit one card in place
model.renumber(IdKind::Surface, |id| id + 1000); // defs + all references
std::fs::write("out.mcnp", model.to_source())?;
```

## Python

```bash
pip install migjorn
```

```python
import migjorn
model = migjorn.Model.from_file("model.mcnp")       # str or pathlib.Path
print(model.surface(113).coeffs)
print(model.transform(5).affine.translation)

cell = model.cell(10)
cell.material = 3                     # void <-> real handled
cell.universe = 2
cell.set_importance("n", 1)

mat = model.material(3)
mat.set_fraction("92235", 0.05)       # an entry by ZAID or index
mat.add_entry("8016.80c", 2.0)

model.data_card("e4").words = [1e-6, "9log", 20]
fmesh_keys = ["geom", "origin", "imesh", "iints", "jmesh", "jints", "kmesh", "kints"]
model.data_card("fmesh14").set_keyword("imesh", "10 20", fmesh_keys)

model.offset("surface", 1_000_000)    # or model.renumber("surface", {1: 100, ...})
for problem in model.validate():      # dangling references, typed
    print(problem.kind, problem.id, problem)
model.save("out.mcnp")
```

An edit MCNP would reject raises `ValueError` and changes nothing. That
covers an unreadable card, a coefficient count the surface does not take,
and a cell parameter given twice.

To build from source instead, build the extension with maturin and run the
self-contained showcase (no external model file needed):

```bash
cd crates/migjorn-py && maturin build --release --out ../../dist
pip install --force-reinstall --no-deps ../../dist/migjorn-*.whl
python crates/migjorn-py/examples/showcase.py
```

See `docs/README.md` for the full build & test workflow.

## Testing

```bash
cargo test                      # Rust unit + integration tests (round-trip, expectations)
```

Regression corpus: drop any `.mcnp` file (or a one-card snippet) into
`tests/corpus/` — it is asserted lossless by both the Rust and Python
round-trip suites automatically, no test code required. For structural
assertions (cell/surface counts, materials, geometry, …), add matching entries
to `tests/expectations.toml`.

Python tests: the acceptance suite lives in `tests/` (parsing, round-trip,
editing, stub drift) and the PyO3-boundary suite in `crates/migjorn-py/tests/`
— run both with `pytest tests crates/migjorn-py/tests -q` against a build of
this checkout's bindings (see `docs/README.md` for the build steps).

Design notes and benchmark results: `docs/`.
