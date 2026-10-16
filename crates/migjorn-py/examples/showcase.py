"""A self-contained tour of the migjorn Python API.

Runs out of the box (no external model file needed):

    python crates/migjorn-py/examples/showcase.py

It parses a small model, reads it as typed cells/surfaces/materials/transforms
and data cards (with MCNP's shortcuts and transform conventions applied), edits
it (value + structural + renumber), composes with another model, and shows that
emission is lossless except where changed. For the large-model / interactive
workload the design targets, point the Rust bench at a big file instead
(`cargo run --release -p migjorn --example bench -- big.mcnp`).
"""

from __future__ import annotations

import migjorn

MODEL = """\
Example reactor pin
1 1 -10.2 -1 u=1 imp:n=1   $ fuel
2 0 1 -2 u=1 imp:n=1       $ gap
3 2 -6.5 2 u=1 imp:n=1     $ clad
10 0 -3 fill=1 imp:n=1     $ pin cell in the lattice
99 0 3 imp:n=0             $ outside world

1 CZ 0.41
2 CZ 0.42
3 CZ 0.60

m1 92235.71c 0.04 92238.71c 0.96   $ fuel
m2 40090.71c 1                      $ zirconium clad
*tr1 0 0 5 90 0 90 180 90 90
fmesh14:n geom=cyl origin 0 0 -5 imesh 0.6 jmesh 0 4i 10 kmesh 1 tr 1
e14 1e-6 9log 20
"""


def rule(title: str) -> None:
    print(f"\n--- {title} " + "-" * (60 - len(title)))


def main() -> None:
    model = migjorn.parse(MODEL)

    rule("parse & explore (O(1) id lookup, typed projection)")
    print(f"title: {model.title!r}")
    print(
        f"{model.num_cells} cells, {model.num_surfaces} surfaces, "
        f"{model.num_materials} materials, {model.num_transforms} transforms"
    )
    fuel = model.cell(1)
    print(
        f"cell 1: material={fuel.material} density={fuel.density} "
        f"void={fuel.is_void} surfaces={fuel.signed_surfaces} u={fuel.universe}"
    )
    print(f"cell 1 imp:n = {fuel.param('imp:n').value!r}")
    print(f"surface 3: {model.surface(3).mnemonic} coeffs={model.surface(3).coeffs}")
    print(f"material 1 entries: {model.material(1).entries}")
    print(f"cell 10 fill: {model.cell(10).fill!r}")
    print(f"universes declared: {model.universe_ids()}")

    rule("transforms, as MCNP builds them")
    tr1 = model.transform(1).affine
    print(f"*tr1: translation={tr1.translation} x' axis={[r[0] for r in tr1.rotation]}")
    print(f"aux point (1, 0, 0) is main point {tr1.apply((1.0, 0.0, 0.0))}")

    rule("data cards: heads, keyword entries, expanded value lists")
    fmesh, e14 = model.data_card("fmesh14"), model.data_card("e14")
    print(
        f"{fmesh.name}: mnemonic={fmesh.mnemonic!r} number={fmesh.number} particle={fmesh.particle!r}"
    )
    for entry in fmesh.keyword_entries(
        ["geom", "origin", "imesh", "jmesh", "kmesh", "tr"]
    ):
        read = entry.words if entry.keyword == "geom" else entry.numbers
        print(f"  {entry.keyword:6} {entry.text!r:12} -> {read}")
    print(f"e14 energies (9LOG expanded): {[f'{e:.3g}' for e in e14.values]}")

    rule("in-card value edits (splice one card; no reparse)")
    model.cell(2).material = 5  # void -> real: a density field appears
    model.cell(2).density = -0.001  # helium gap
    print(
        f"cell 2 now: material={model.cell(2).material} "
        f"density={model.cell(2).density} void={model.cell(2).is_void}"
    )
    model.cell(3).set_importance("n", 2)
    model.cell(1).set_param("vol", 1.5)  # absent: added
    print(f"cell 1 after set_param: {model.cell(1).text.strip()!r}")
    model.cell(10).universe = 2
    print(f"cell 10 after universe = 2: {model.cell(10).text.strip()!r}")
    model.cell(10).universe = None

    rule("materials and data cards, value by value")
    fuel_mat = model.material(1)
    fuel_mat.set_fraction("92235", 0.05)  # by ZAID, library suffix optional
    fuel_mat.set_fraction("92238.71c", 0.95)
    fuel_mat.add_entry("8016.71c", 2.0)
    fuel_mat.set_keyword("nlib", "71c")
    print(f"m1: {fuel_mat.text.strip()!r}")
    e14.words = [1e-6, "9log", 14]
    fmesh.set_keyword(
        "imesh", 0.65, ["geom", "origin", "imesh", "jmesh", "kmesh", "tr"]
    )
    print(f"e14: {e14.text.strip()!r}")
    print(f"fmesh14 imesh: {fmesh.text.split('imesh')[1].split('jmesh')[0].strip()!r}")

    rule("structural edits (local Vec ops; other handles stay valid)")
    clad = model.cell(3)  # a live handle
    new = model.add_cell("4 2 -6.5 -1 3 u=1 imp:n=1  $ extra clad ring")
    print(f"added cell {new.id}; num_cells now {model.num_cells}")
    print(f"handle to cell 3 still valid after the add: id={clad.id}")
    model.cell(99).remove()
    print(f"removed cell 99 -> lookup returns {model.cell(99)}")
    tr2 = model.add_transform("tr2 0 0 -5")
    print(f"added transform {tr2.id}; num_transforms now {model.num_transforms}")

    rule("generic data cards (sdef, mode, ... — no bespoke typed view)")
    source = model.add_data_card("sdef pos=0 0 0")
    print(f"added data card {source.name!r}: {source.text.strip()!r}")
    source.text = "sdef pos=0 0 1"
    print(f"edited in place: {source.text.strip()!r}")
    print(f"removed: {source.remove()}")

    rule("renumbering (definitions AND references move together)")
    model.offset("surface", 1000)  # constant shift
    print(
        f"surface def + cell ref: {model.surface(1001).text.strip()!r} | "
        f"cell 1 surfaces={model.cell(1).signed_surfaces}"
    )
    model.renumber("cell", {1: 101})  # dict form (unmapped unchanged)
    print(f"cell 1 renumbered to {model.cell(101).id}")

    rule("validate & compose")
    problems = model.validate()
    print(
        f"validate: {len(problems)} problem(s)"
        + (f" (first: {problems[0]})" if problems else "")
    )
    for p in problems:
        print(f"  undefined {p.kind} {p.id}, referenced by cell {p.cell}")

    other = migjorn.parse("Bolt-on\n500 0 -900 imp:n=1\n\n900 SO 50\n\nm50 1001 1\n")
    model.merge([other])
    print(
        f"after merge: {model.num_cells} cells, cell 500 present: "
        f"{model.cell(500) is not None}"
    )

    pin = migjorn.parse(MODEL).extract_universe(1)
    print(f"extract_universe(1): {pin.num_cells} cells, {pin.num_surfaces} surfaces")

    rule("lossless emission")
    clean = migjorn.parse(MODEL)
    assert clean.to_source() == MODEL, "round-trip must be byte-identical"
    print("parse(t).to_source() == t  [OK]  (byte-for-byte)")
    print("first 2 lines of the edited model:")
    for line in model.to_source().splitlines()[:2]:
        print(f"  {line}")


if __name__ == "__main__":
    main()
