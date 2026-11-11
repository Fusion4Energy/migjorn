"""Tests for the PyO3 boundary itself.

The top-level ``tests/`` suite (parsing, round-trip, editing) exercises the
public API surface, but does so through calls that happen to succeed. Nothing
there proves what happens at the FFI boundary when things go wrong or when
handles outlive the state they point at. This suite covers that layer
specifically:

- exception mapping (which Rust error becomes which Python exception, and
  with what message)
- live-handle semantics: a handle into a removed card must raise, not read
  garbage or panic across the boundary
- diagnostics content surviving the boundary intact
- the composition API (validate / merge / extract_universe /
  extract_cells) and the per-field mutators (set_coeff(s), set_fraction,
  set_zaid, ...)

Run against a build of *this* checkout's bindings, e.g.:
    cd crates/migjorn-py && maturin build --release --out ../../dist
    pip install --force-reinstall --no-deps ../../dist/migjorn-*.whl
    pytest crates/migjorn-py/tests -q
"""

from __future__ import annotations

import migjorn
import pytest

MODEL = """\
Example model
1 1 -1.0 -1 2 #3 imp:n=1 $ fuel
2 0 1 imp:n=0
3 0 -2 imp:n=1

1 SO 5
2 PX 0

m1 1001.31c 0.667 8016.31c 0.333
tr1 0 0 5
sdef pos=0 0 0
"""

MALFORMED = """\
Malformed input the parser must recover from (never panic)
1 1 -1.0 -1 imp:n=1
2 0 1 -              $ dangling geometry operator
3 0 ((1 2 imp:n=1   $ unbalanced parentheses
4 9 -1.0 imp:n=1    $ material with no geometry surfaces

1 SO 5
2 PX
3 GQ 1 1 1          $ too few coefficients

m1 1001 zzz         $ non-numeric fraction
mt99
"""


# --- exception mapping -------------------------------------------------------


def test_no_such_field_raises_value_error() -> None:
    # cell 2 is void: no density field exists to set.
    model = migjorn.parse(MODEL)
    with pytest.raises(ValueError, match="cell 2 is void, so it has no density"):
        cell = model.cell(2)
        assert cell is not None
        cell.density = -2.0


def test_add_card_with_no_matching_block_raises_value_error() -> None:
    # A model with no data block at all: nowhere to append a material.
    model = migjorn.parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n")
    with pytest.raises(ValueError, match="no block of this kind"):
        model.add_material("m1 1001 1")


def test_merge_error_reports_every_conflicting_id() -> None:
    a = migjorn.parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n")
    b = migjorn.parse("t\n1 0 -2 imp:n=1\n\n1 SO 6\n\nm2 8016 1\n")
    assert issubclass(migjorn.MergeError, ValueError)
    with pytest.raises(migjorn.MergeError) as exc:
        a.merge([b])
    # both the shared cell id and the shared surface id must be named
    assert "cell" in str(exc.value)
    assert "surface" in str(exc.value)
    # a failed merge must not have partially applied
    assert a.num_cells == 1
    assert a.num_surfaces == 1


# --- removed-handle semantics -------------------------------------------------


@pytest.mark.parametrize(
    "get_handle",
    [
        lambda m: m.cell(2),
        lambda m: m.surface(2),
    ],
)
def test_using_a_removed_handle_raises_value_error(get_handle) -> None:
    model = migjorn.parse(MODEL)
    handle = get_handle(model)
    get_handle(model).remove()
    with pytest.raises(ValueError):
        handle.id  # noqa: B018 - accessing the getter is the point


def test_removed_material_handle_raises_on_every_getter() -> None:
    model = migjorn.parse(MODEL)
    mat = model.material(1)
    assert mat is not None
    model.material(1).remove()
    with pytest.raises(ValueError):
        mat.entries  # noqa: B018 - accessing the getter is the point
    with pytest.raises(ValueError):
        mat.well_formed  # noqa: B018 - accessing the getter is the point


def test_a_stale_handle_from_before_an_unrelated_edit_still_resolves() -> None:
    """Removing one card must not invalidate handles to other cards (no
    whole-model reindex/flush hiding behind an edit)."""
    model = migjorn.parse(MODEL)
    fuel = model.cell(1)
    assert fuel is not None
    model.cell(3).remove()
    assert fuel.id == 1
    assert fuel.material == 1


# --- diagnostics content survive the boundary ---------------------------------


def test_diagnostics_content_crosses_the_boundary_intact() -> None:
    model = migjorn.parse(MALFORMED)
    messages = {d.message for d in model.diagnostics}
    assert "unrecognized token `-`" in messages
    assert "cell 4 is not well formed" in messages
    assert "surface 2 is not well formed" in messages
    assert "material 1 has an unreadable entry" in messages
    for d in model.diagnostics:
        assert d.severity in ("error", "warning")
        assert 0 <= d.start <= d.end <= len(MALFORMED)
    # malformed input must still round-trip losslessly through the bindings
    assert model.to_source() == MALFORMED


def test_well_formed_reflects_the_diagnostics() -> None:
    model = migjorn.parse(MALFORMED)
    cell = model.cell(4)
    assert cell is not None
    assert cell.well_formed is False
    surf = model.surface(2)
    assert surf is not None
    assert surf.well_formed is False
    cell = model.cell(1)
    assert cell is not None
    assert cell.well_formed is True


# --- composition: validate / merge / extract ----------------------------------


def test_validate_reports_dangling_references() -> None:
    model = migjorn.parse(
        "t\n1 1 -1.0 -99 imp:n=1\n2 0 -1 #7 fill=3 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n"
    )
    problems = model.validate()
    joined = "\n".join(str(p) for p in problems)
    assert "undefined surface 99" in joined
    assert "undefined cell 7" in joined
    assert "undefined universe 3" in joined


def test_validate_is_empty_for_a_consistent_model() -> None:
    assert migjorn.parse(MODEL).validate() == []


def test_extract_universe_pulls_only_its_dependencies() -> None:
    model = migjorn.parse(
        "t\n"
        "1 1 -1.0 -1 u=5 imp:n=1\n"
        "2 0 -2 u=7 imp:n=1\n"
        "\n1 SO 5\n2 SO 6\n\nm1 1001 1\nm2 8016 1\n"
    )
    u5 = model.extract_universe(5)
    assert u5.num_cells == 1
    assert u5.cell(1) is not None
    assert u5.surface(2) is None
    assert u5.material(2) is None


def test_extract_universe_0_takes_only_rootless_cells() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n2 0 -2 u=5 imp:n=1\n\n1 SO 5\n2 SO 6\n\nm1 1001 1\n"
    )
    root = model.extract_universe(0)
    assert root.num_cells == 1
    assert root.cell(2) is None


def test_extract_universe_does_not_recurse_into_filled_sub_universes() -> None:
    # extract_universe pulls only universe 5's own cell and leaves the fill=
    # dangling; recursing across universe boundaries is extract_cells' job.
    model = migjorn.parse(
        "t\n"
        "1 0 -1 u=5 fill=7 imp:n=1\n"
        "2 1 -1.0 -2 u=7 imp:n=1\n"
        "\n1 SO 5\n2 SO 6\n\nm1 1001 1\n"
    )
    u5 = model.extract_universe(5)
    assert u5.num_cells == 1
    assert u5.cell(1) is not None
    assert u5.cell(2) is None


def test_extract_cells_recurses_through_fill_like_and_complement() -> None:
    model = migjorn.parse(
        "t\n"
        "1 0 -1 fill=5 imp:n=1\n"
        "2 1 -1.0 -2 u=5 imp:n=1\n"
        "3 0 -3 #2 imp:n=1\n"
        "4 LIKE 3 BUT trcl=1 imp:n=1\n"
        "\n1 SO 5\n2 SO 6\n3 SO 7\n\nm1 1001 1\n"
    )
    extracted = model.extract_cells([4])
    assert extracted.num_cells == 3
    assert extracted.cell(4) is not None
    assert extracted.cell(3) is not None
    assert extracted.cell(2) is not None
    assert extracted.cell(1) is None


def test_extract_cells_ignores_unknown_ids() -> None:
    model = migjorn.parse("t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n")
    extracted = model.extract_cells([1, 999])
    assert extracted.num_cells == 1


def test_merge_combines_disjoint_models() -> None:
    a = migjorn.parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n")
    b = migjorn.parse("t\n2 0 -2 imp:n=1\n\n2 SO 6\n\nm2 8016 1\n")
    a.merge([b])
    assert a.num_cells == 2
    assert a.num_surfaces == 2
    assert a.num_materials == 2
    assert a.cell(2) is not None
    assert a.surface(2) is not None


# --- per-field mutators through the boundary ----------------------------------


def test_surface_set_coeff_and_set_coeffs() -> None:
    model = migjorn.parse(MODEL)
    surf = model.surface(1)
    assert surf is not None
    surf.set_coeff(0, 9.0)
    assert surf.coeffs == [9.0]
    with pytest.raises(ValueError, match="SO takes 1 coefficient, not 2"):
        surf.coeffs = [1.0, 2.0]
    surf.coeffs = [3.0]
    assert surf.coeffs == [3.0]


def test_material_set_fraction_and_set_zaid() -> None:
    model = migjorn.parse(MODEL)
    mat = model.material(1)
    assert mat is not None
    mat.set_fraction(0, 0.5)
    mat.set_zaid(1, "8017.31c")
    assert mat.entries[0] == ("1001.31c", 0.5)
    assert mat.entries[1] == ("8017.31c", 0.333)


def test_transform_set_values() -> None:
    model = migjorn.parse(MODEL)
    tr = model.transform(1)
    assert tr is not None
    tr.values = [1.0, 2.0, 3.0]
    assert tr.values == [1.0, 2.0, 3.0]
    assert tr.affine.translation == (1.0, 2.0, 3.0)


def test_add_transform_appends_and_is_visible() -> None:
    model = migjorn.parse(MODEL)
    before = model.num_transforms
    tr = model.add_transform("tr2 0 0 5")
    assert model.num_transforms == before + 1
    assert tr.id == 2
    assert model.transform(2) is not None
    assert "tr2 0 0 5" in model.to_source()


def test_data_cards_reads_generic_cards_including_sdef() -> None:
    model = migjorn.parse(MODEL)
    names = {dc.name for dc in model.data_cards()}
    assert "sdef" in names
    assert "m1" in names  # superset: Mn/TRn are Data cards too
    assert "tr1" in names
    sdef = next(dc for dc in model.data_cards() if dc.name == "sdef")
    assert sdef.particle is None
    assert sdef.starred is False
    assert "sdef" in sdef.text


def test_add_data_card_appends_and_is_readable() -> None:
    model = migjorn.parse(MODEL)
    dc = model.add_data_card("mode n")
    assert dc.name == "mode"
    assert dc.particle is None
    assert dc.starred is False
    assert "mode n" in model.to_source()


def test_data_card_set_text() -> None:
    model = migjorn.parse(MODEL)
    dc = model.add_data_card("sdef pos=0 0 0")
    dc.text = "sdef pos=1 1 1"
    assert "sdef pos=1 1 1" in dc.text
    assert "sdef pos=1 1 1" in model.to_source()


def test_data_card_remove() -> None:
    model = migjorn.parse(MODEL)
    dc = model.add_data_card("mode n")
    assert dc.remove() is True
    assert dc.remove() is False
    with pytest.raises(ValueError, match="removed"):
        _ = dc.text


def test_cell_param_lifecycle_through_bindings() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(3)
    assert cell is not None
    cell.set_param("imp:n", 2)
    assert cell.param("imp:n").value == "2"  # type: ignore
    cell.set_param("tmp", 2.5e-8)  # absent: added
    assert cell.param("tmp").value == "2.5e-8"  # type: ignore
    cell.add_param("vol=7")
    with pytest.raises(ValueError, match="already has `vol`"):
        cell.add_param("vol=8")
    assert cell.param("vol").value == "7"  # type: ignore
    assert cell.remove_param("vol") is True
    assert cell.param("vol") is None


def test_append_comment() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(1)
    assert cell is not None
    cell.append_comment("note")
    assert "note" in model.to_source()


# --- __repr__ / __str__ -------------------------------------------------------


def test_model_repr_is_a_short_summary_and_str_is_the_full_source() -> None:
    model = migjorn.parse(MODEL)
    assert repr(model) == (
        'Model(title="Example model", 3 cells, 2 surfaces, 1 materials, 1 transforms)'
    )
    assert str(model) == model.to_source()


def test_handle_str_is_the_card_text_and_repr_shows_the_id() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(1)
    assert repr(cell) == "Cell(id=1)"
    assert str(cell) == cell.text

    surf = model.surface(1)
    assert repr(surf) == "Surface(id=1)"
    assert str(surf) == surf.text

    mat = model.material(1)
    assert repr(mat) == "Material(id=1)"
    assert str(mat) == mat.text

    tr = model.transform(1)
    assert repr(tr) == "Transform(id=1)"
    assert str(tr) == tr.text

    dc = next(d for d in model.data_cards() if d.name == "sdef")
    assert repr(dc) == 'DataCard(name="sdef")'
    assert str(dc) == dc.text


def test_removed_handle_repr_is_safe_but_str_still_raises() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(1)
    model.cell(1).remove()
    assert repr(cell) == "Cell(<removed>)"
    with pytest.raises(ValueError, match="removed"):
        str(cell)


# --- module-level surface -----------------------------------------------------


def test_parse_function_and_model_constructor_agree() -> None:
    a = migjorn.parse(MODEL)
    b = migjorn.Model(MODEL)
    assert a.to_source() == b.to_source() == MODEL


def test_module_exposes_version_and_merge_error() -> None:
    assert isinstance(migjorn.__version__, str)
    assert issubclass(migjorn.MergeError, ValueError)


def test_from_file_and_save_round_trip(tmp_path) -> None:
    path = tmp_path / "model.mcnp"
    path.write_text(MODEL, encoding="utf-8")
    model = migjorn.Model.from_file(str(path))
    assert model.to_source() == MODEL

    out_path = tmp_path / "out.mcnp"
    model.save(str(out_path))
    assert out_path.read_text(encoding="utf-8") == MODEL


def test_from_file_missing_path_raises_ioerror(tmp_path) -> None:
    with pytest.raises(OSError):
        migjorn.Model.from_file(str(tmp_path / "does_not_exist.mcnp"))


# --- typed values: fills, transforms, value lists, keyword cards ---------------


def test_fill_reads_and_writes_typed_values() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n2 0 -1 u=1 lat=1 fill=0:1 0:0 0:0 4 (2) -7\n\n1 SO 5\n\n"
    )
    cell = model.cell(1)
    assert cell.fill is None
    cell.fill = migjorn.Fill(
        3, migjorn.TransformSpec.inline([0, 0, 5, 30, 60, 90], degrees=True)
    )
    assert "*fill=3 (0 0 5 30 60 90)" in cell.text
    assert cell.fill == migjorn.Fill(
        3, migjorn.TransformSpec.inline([0, 0, 5, 30, 60, 90], True)
    )
    assert cell.fill.transform.degrees
    cell.fill = migjorn.Fill(4, migjorn.TransformSpec(30))
    assert "fill=4 (30)" in cell.text and "*" not in cell.text
    cell.fill = None
    assert cell.param("fill") is None

    array = model.cell(2).fill
    assert array.is_array and array.universe is None
    assert array.ranges == ((0, 1), (0, 0), (0, 0))
    assert array.entries == [(4, migjorn.TransformSpec(2)), (-7, None)]
    assert array.universes == [4, -7]


def test_trcl_resolves_to_an_affine_transform() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 trcl=2 imp:n=1\n\n1 SO 5\n\ntr2 1 2 3 0 1 0 -1 0 0 0 0 1\n"
    )
    spec = model.cell(1).trcl
    assert spec == migjorn.TransformSpec(2) and spec.number == 2 and spec.values is None
    affine = spec.affine(model)
    assert affine.translation == (1.0, 2.0, 3.0)
    assert affine.apply((1.0, 0.0, 0.0)) == (1.0, 3.0, 3.0)
    assert affine.inverse().apply(affine.apply((0.5, -1.0, 2.0))) == pytest.approx(
        (0.5, -1.0, 2.0)
    )
    assert affine == model.transform(2).affine
    model.cell(1).trcl = migjorn.TransformSpec.inline([0, 0, 9])
    assert model.cell(1).trcl.affine(model).translation == (0.0, 0.0, 9.0)
    with pytest.raises(migjorn.ReadError, match="TR5"):
        migjorn.TransformSpec(5).affine(model)


def test_affine_follows_mcnp_conventions() -> None:
    # m = -1: the displacement is the main origin in auxiliary coordinates
    a = migjorn.Affine.from_mcnp([1, 2, 3, 0, 1, 0, -1, 0, 0, 0, 0, 1, -1])
    assert a.apply((1.0, 2.0, 3.0)) == pytest.approx((0.0, 0.0, 0.0))
    # one vector: MCNP completes the frame itself
    b = migjorn.Affine.from_mcnp([0, 0, 0, 1, 0, 0])
    assert b.rotation[2][1] == pytest.approx(0.0637922)
    # a reflection is kept
    assert migjorn.Affine.from_mcnp([0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, -1]).is_reflection
    assert migjorn.Affine.identity().then(a) == a
    with pytest.raises(migjorn.ReadError):
        migjorn.Affine.from_mcnp([0, 0, 0, 1])


def test_value_lists_expand_shortcuts() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n\n1 s 0 2r 5\n\ne4 1 2i 4 1.5m 3i 300\nvol 1 2j 4\n"
    )
    assert model.surface(1).coeffs == [0.0, 0.0, 0.0, 5.0]
    e4, vol = model.data_cards()
    assert e4.mnemonic == "e" and e4.number == 4
    assert e4.values == [1, 2, 3, 4, 6, 78, 152, 226, 300]  # as MCNP reads it
    assert vol.values == [1.0, None, None, 4.0]
    assert vol.words == ["1", "2j", "4"]
    with pytest.raises(migjorn.ReadError, match="no value before"):
        _ = migjorn.parse("t\n1 0 -1\n\n1 so 5\n\ne4 2r 1\n").data_cards()[0].values


def test_keyword_cards() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n\n1 SO 5\n\nFMESH14:n geom=cyl IMESH 1 2r iints=2 3r out ij\n"
    )
    fmesh = model.data_cards()[0]
    assert (fmesh.name, fmesh.mnemonic, fmesh.number, fmesh.particle) == (
        "FMESH14",
        "fmesh",
        14,
        "n",
    )
    entries = fmesh.keyword_entries(["geom", "imesh", "iints", "out"])
    assert [e.keyword for e in entries] == ["geom", "imesh", "iints", "out"]
    assert entries[0].words == ["cyl"]
    assert entries[1].name == "IMESH" and entries[1].numbers == [1.0, 1.0, 1.0]
    assert entries[2].text == "2 3r"
    with pytest.raises(migjorn.ReadError, match="before any keyword"):
        fmesh.keyword_entries(["imesh"])


def test_material_keywords_and_read_files() -> None:
    model = migjorn.parse(
        "t\n1 1 -1 -1 imp:n=1\nread file=cells.i\n\n1 SO 5\n\nm1 1001.80c 1 NLIB=.80c\n"
    )
    mat = model.material(1)
    assert mat.entries == [("1001.80c", 1.0)]
    assert mat.keywords == {"nlib": ".80c"}
    assert mat.well_formed
    assert model.read_files() == ["cells.i"]
    assert model.num_cells == 1


def test_renumber_and_offset_by_kind() -> None:
    model = migjorn.parse(MODEL)
    model.offset("surfaces", 100)
    assert model.surface(101) is not None
    model.renumber("cell", {1: 11})
    assert model.cell(11) is not None
    with pytest.raises(ValueError, match="unknown id kind"):
        model.renumber("cels", {})


def test_renumber_follows_and_reports_data_card_references() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n2 0 1 imp:n=0\n\n1 SO 5\n\n"
        "sdef cel=d1\nsi1 l 1 2\ncf4 1 2M\n"
    )
    assert model.renumber("cell", {1: 11, 2: 12}) == [
        "cf4: `2M` among cell numbers stands for ids it does not write"
    ]
    assert "si1 l 11 12" in model.to_source()
    assert model.offset("surface", 1) == []
    model.cell(12).remove()
    [problem] = model.validate()
    assert str(problem) == "data card si1: references undefined cell 12"
    assert (problem.kind, problem.id, problem.card) == ("cell", 12, "si1")


def test_adding_a_cell_warns_about_per_cell_cards() -> None:
    model = migjorn.parse("t\n1 0 -1\n\n1 SO 5\n\nimp:n 1\n")
    with pytest.warns(UserWarning, match="no entry in imp, which"):
        model.add_cell("2 0 1")
    assert model.to_source().endswith("imp:n 1\n")  # left as it is


def test_unreadable_values_raise_read_error() -> None:
    model = migjorn.parse("t\n1 0 -1 u=1.5 imp:n=1\n\n1 SO 5\n\n")
    with pytest.raises(migjorn.ReadError, match="not an integer"):
        model.cell(1).universe  # noqa: B018 - accessing the getter is the point
    assert issubclass(migjorn.ReadError, ValueError)


def test_card_text_can_be_replaced_and_is_reindexed() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(1)
    cell.text = "7 0 -1 imp:n=1"
    assert model.cell(1) is None
    assert model.cell(7).is_void
    assert cell.line == 2


# --- Python protocols ----------------------------------------------------------


def test_files_open_and_save_through_path_objects(tmp_path) -> None:
    source = tmp_path / "in.i"
    source.write_text(MODEL, encoding="utf-8")
    model = migjorn.Model.from_file(source)
    model.save(tmp_path / "out.i")
    assert (tmp_path / "out.i").read_text(encoding="utf-8") == MODEL
    with pytest.raises(FileNotFoundError):
        migjorn.Model.from_file(tmp_path / "missing.i")


def test_copies_are_independent() -> None:
    import copy
    import pickle

    model = migjorn.parse(MODEL)
    for other in (
        model.copy(),
        copy.copy(model),
        copy.deepcopy(model),
        pickle.loads(pickle.dumps(model)),
    ):
        assert other.to_source() == MODEL
        other.cell(1).material = 2
        assert model.cell(1).material == 1


def test_handles_compare_by_card() -> None:
    model = migjorn.parse(MODEL)
    assert model.cell(1) == model.cell(1)
    assert model.cell(1) != model.cell(2)
    assert model.cell(1) in model.cells()
    assert len({model.cell(1), model.cell(1), model.cell(2)}) == 2
    assert model.material(1) != model.data_cards()[0]  # different handle kinds
    assert migjorn.parse(MODEL).cell(1) != model.cell(1)  # different models
    assert model.data_card("m1") == model.data_cards()[0]


def test_assigning_an_id_points_at_the_two_ways_to_change_one() -> None:
    model = migjorn.parse(MODEL)
    with pytest.raises(AttributeError, match=r'renumber\("cell"'):
        model.cell(1).id = 5  # type: ignore[misc]
    with pytest.raises(AttributeError, match=r"surface\.set_id\(new\)"):
        model.surface(1).id = 5  # type: ignore[misc]
    assert model.cell(1) is not None


def test_values_are_written_from_str_int_or_float() -> None:
    model = migjorn.parse(MODEL)
    cell = model.cell(1)
    cell.set_param("vol", 2)
    cell.set_param("tmp", 1.5)
    cell.set_param("imp:n", "3")
    assert [p.value for p in cell.params][-2:] == ["2", "1.5"]
    with pytest.raises(TypeError, match="not a bool"):
        cell.set_param("vol", True)
    with pytest.raises(TypeError, match="not list"):
        cell.set_param("vol", [1])


def test_validate_returns_typed_problems() -> None:
    model = migjorn.parse("t\n1 9 -1.0 -99 imp:n=1\n\n1 3 SO 5\n\nm1 1001 1\nf4:n 7\n")
    problems = {(p.kind, p.id): p for p in model.validate()}
    assert problems[("material", 9)].cell == 1
    assert problems[("surface", 99)].cell == 1
    assert problems[("transform", 3)].surface == 1
    assert problems[("cell", 7)].card == "f4"
    assert str(problems[("surface", 99)]) == "cell 1: references undefined surface 99"


def test_geometry_expr_mirrors_the_rust_tree() -> None:
    model = migjorn.parse("t\n1 0 -1 (2:-470.3) #4 imp:n=1\n\n1 so 5\n\n")
    expr = model.cell(1).geometry_expr
    assert expr.kind == "and"
    a, b, c = expr.operands
    assert (a.kind, a.surface) == ("surface", -1)
    assert b.kind == "or" and [o.surface for o in b.operands] == [2, -470]
    assert b.operands[1].facet == 3
    assert (c.kind, c.cell) == ("complement", 4)
    assert str(expr) == "-1 (2:-470.3) #4"
    with pytest.raises(migjorn.ReadError):
        _ = migjorn.parse("t\n1 0 -1 ( imp:n=1\n\n1 so 5\n\n").cell(1).geometry_expr


def test_tally_bins_as_mcnp_makes_them() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 imp:n=1\n\n1 so 5\n\n"
        "f4:n T (8 9 < 7[0:1 0:0 0:0] < 3) (1 2) 1 1i 3\nf5:n 0 0 0 1\nf14:n 7[0 0 0]\n"
    )
    bins = model.data_card("f4").tally_bins()
    assert [str(b) for b in bins] == [
        "(8<7[0 0 0]<3)",
        "(9<7[0 0 0]<3)",
        "(8<7[1 0 0]<3)",
        "(9<7[1 0 0]<3)",
        "(1 2)",
        "1",
        "2",
        "3",
        "T",
    ]
    chain, group, total = bins[2], bins[4], bins[-1]
    assert [[str(r) for r in level] for level in chain.levels] == [
        ["8"],
        ["7[1 0 0]"],
        ["3"],
    ]
    lattice = chain.levels[1][0]
    assert (lattice.number, lattice.element, lattice.facet) == (7, (1, 0, 0), None)
    assert chain.first == chain.levels[0][0] and chain.first.number == 8
    assert group.first is None and [r.number for r in group.levels[0]] == [1, 2]
    assert total.is_total and total.levels == [] and total.first is None
    assert repr(chain) == 'TallyBin("(8<7[1 0 0]<3)")'
    # values compare and hash: bins can key MCTAL results
    assert len(set(model.data_card("f4").tally_bins()) | set(bins)) == len(bins)
    with pytest.raises(migjorn.ReadError, match="not a cell or surface tally"):
        model.data_card("f5").tally_bins()
    with pytest.raises(migjorn.ReadError, match="first level"):
        model.data_card("f14").tally_bins()


def test_lines_follow_edits() -> None:
    model = migjorn.parse("t\n1 0 -1\n2 0 1\n\n1 so 5\n\n")
    assert model.cell(2).line == 3
    model.cell(1).text = "1 0 -1\n     imp:n=1\n"
    assert model.cell(2).line == 4
    assert model.surface(1).line == 6


def test_comments_and_header_drop_markers_and_line_ends() -> None:
    src = (
        "t\r\nC HNB3 closure plate\r\n1 0 -1 $ NB CELL - PBS53 - HNB\r\n"
        "     imp:n=1 $ #260062\r\n2 0 1\r\n\r\n1 so 5\r\n\r\nfc4 $ label\r\n"
    )
    model = migjorn.parse(src)
    cell = model.cell(1)
    assert cell.header == ["HNB3 closure plate"]
    assert cell.comments == ["NB CELL - PBS53 - HNB", "#260062"]
    assert model.cell(2).header == [] and model.cell(2).comments == []
    assert model.data_card("fc4").comments == []


def test_universe_graph() -> None:
    model = migjorn.parse(
        "t\n1 0 -1 fill=1 (5)\n2 0 1\n10 0 -1 u=1\n20 0 -1 u=7\n21 0 -1 u=7 fill=x\n"
        "\n1 so 5\n\ntr5 0 0 1\n"
    )
    graph = model.universe_graph()
    assert graph.universes() == [0, 1, 7]
    assert graph.cells(0) == [1, 2] and graph.cells(7) == [20]
    (p,) = graph.placements(1)
    assert (p.cell, p.parent, p.lattice, p.trcl) == (1, 0, False, None)
    assert p.transform == migjorn.TransformSpec(5)
    assert graph.reachable() == [0, 1] and graph.unreachable() == [7]
    assert [cell for cell, _ in graph.unread] == [21]
    assert graph.data_cards == []

    with pytest.warns(UserWarning, match="u may set U, FILL"):
        graph = migjorn.parse("t\n1 0 -1\n\n1 so 5\n\nu 0\n").universe_graph()
    assert graph.data_cards == ["u"]
