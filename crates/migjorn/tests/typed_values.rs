//! Typed reads: fills, transforms, value lists, keyword cards, surface
//! references, scalar parameters, and the well-formed / diagnostic signal when
//! one of them cannot be read.

use migjorn::{Affine, Fill, FillEntry, IdKind, Model, Severity, SurfaceRef, TransformSpec};

fn model(cells: &str, surfaces: &str, data: &str) -> Model {
    Model::parse(&format!("t\n{cells}\n\n{surfaces}\n\n{data}\n"))
}

fn cells(cells: &str) -> Model {
    model(cells, "1 SO 5\n2 RPP -1 1 -1 1 -1 1", "m1 1001 1")
}

fn inline(values: &[f64], degrees: bool) -> TransformSpec {
    TransformSpec::Inline {
        values: values.to_vec(),
        degrees,
    }
}

#[test]
fn zoo_style_fill_array() {
    // The shape used by llevant's `universes.i`: transform groups inside the
    // array, both a TR number and an inline displacement.
    let m = cells("1 0 -1 lat=1 u=3 fill=-1:0 0:0 0:0 4 (4) 5 (0.5 0 0) imp:n=1");
    let c = m.cell(1).unwrap();
    assert!(c.well_formed(), "{:?}", c.diagnostics());
    assert_eq!(
        c.fill().unwrap().unwrap(),
        Fill::Array {
            ranges: [(-1, 0), (0, 0), (0, 0)],
            entries: vec![
                FillEntry {
                    universe: 4,
                    transform: Some(TransformSpec::Number(4)),
                },
                FillEntry {
                    universe: 5,
                    transform: Some(inline(&[0.5, 0.0, 0.0], false)),
                },
            ],
        }
    );
    assert_eq!(c.lattice(), Ok(Some(1)));
    assert_eq!(c.universe(), Ok(Some(3)));
}

#[test]
fn a_bad_fill_array_is_not_well_formed_and_says_why() {
    let m = cells("1 0 -1 lat=1 fill=0:1 0:1 0:0 1 2 3 imp:n=1");
    let c = m.cell(1).unwrap();
    let err = c.fill().unwrap_err();
    assert_eq!(err.message, "fill array has 3 entries for 4 elements");
    assert_eq!(&c.text()[err.span.clone()], "0:1 0:1 0:0 1 2 3");
    assert!(!c.well_formed());
    let diags = c.diagnostics();
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(
        diags[0].message,
        "cell 1: fill array has 3 entries for 4 elements"
    );
    assert_eq!(diags[0].slot, Some(c.slot()));
    // the card-local span is the error's
    assert_eq!(diags[0].span, err.span);
    // and the same problem is in the model-wide list, against the cell's slot
    assert!(m
        .diagnostics()
        .iter()
        .any(|d| d.slot == Some(c.slot()) && d.message.contains("3 entries")));
}

#[test]
fn star_fill_with_inline_transform() {
    let m = cells("1 0 -1 *fill=7 (1 2 3 30 60 90 120 30 90 90 90 0) imp:n=1");
    let Some(Fill::Single {
        universe: 7,
        transform: Some(TransformSpec::Inline { values, degrees }),
    }) = m.cell(1).unwrap().fill().unwrap()
    else {
        panic!()
    };
    assert!(degrees);
    assert_eq!(values.len(), 12);
}

#[test]
fn trcl_forms_from_the_reference_model() {
    let m = cells(
        "1 0 -1 trcl=111 imp:n=1\n\
         2 0 -1 trcl=(284.0 1 0) imp:n=1\n\
         3 0 -1 *trcl=(314.0 0 0  30 60 90  120 30 90  90 90 0) imp:n=1\n\
         4 0 -1 trcl=(1 2 3 4) imp:n=1",
    );
    let trcl = |id| m.cell(id).unwrap().trcl();
    assert_eq!(trcl(1), Ok(Some(TransformSpec::Number(111))));
    assert_eq!(trcl(2), Ok(Some(inline(&[284.0, 1.0, 0.0], false))));
    assert!(matches!(
        trcl(3),
        Ok(Some(TransformSpec::Inline { degrees: true, .. }))
    ));
    assert!(trcl(4).is_err());
    assert!(!m.cell(4).unwrap().well_formed());
    assert!(m.cell(1).unwrap().well_formed());
    assert_eq!(cells("1 0 -1 imp:n=1").cell(1).unwrap().trcl(), Ok(None));
}

#[test]
fn trcl_resolves_to_the_transform_mcnp_applies() {
    let m = model(
        "1 0 -1 trcl=2 imp:n=1\n2 0 -1 *trcl=(1 2 3 0 90 90 90 0 90 90 90 0) imp:n=1\n3 0 -1 trcl=9 imp:n=1",
        "1 SO 5",
        "tr2 0 0 7",
    );
    let affine = |id| m.cell(id).unwrap().trcl().unwrap().unwrap().affine(&m);
    assert_eq!(affine(1).unwrap().translation, [0.0, 0.0, 7.0]);
    let a = affine(2).unwrap();
    assert_eq!(a.translation, [1.0, 2.0, 3.0]);
    assert!(a.rotation[0][0] > 0.999_999);
    assert!(affine(3)
        .unwrap_err()
        .message
        .contains("TR9 is not defined"));
}

#[test]
fn transform_cards_read_like_mcnp() {
    // Each case was run through MCNP 6.2 and 6.3 on a surface transform.
    let m = model(
        "1 0 -1 imp:n=1",
        "1 SO 5",
        "tr1 0 0 0 1 0 0 2J 0 0 1\n\
         tr2 0 0 0\n\
         *tr3 1 2 3 30 60 90 120 30 90 90 90 0\n\
         *tr4 -2117.17887\n\
         tr5 5 0 0 1 0 0 0 1\n\
         tr6 5 0 0 9J\n\
         tr7 5 0 0 1 0 0 0 1 0 3J\n\
         tr8\n\
         tr9 1 2 3 3J 0 0 -1 0 1 0\n\
         tr10 1 2r 0 1 0 0 0 1 1 0 0",
    );
    let tr1 = m.transform(1).unwrap();
    // 11 values: MCNP stops, "surface transformation 1 is incorrectly defined"
    assert!(!tr1.well_formed());
    assert_eq!(tr1.values().expand().unwrap().len(), 11);
    assert!(tr1.diagnostics()[0].message.contains("11 values"));
    assert!(m
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("transform 1")));
    assert!(m.transform(2).unwrap().well_formed());
    assert!(m.transform(3).unwrap().well_formed());
    // one value: the rest of the displacement defaults to 0
    assert_eq!(
        m.transform(4).unwrap().affine().unwrap().translation,
        [-2117.17887, 0.0, 0.0]
    );
    // 8 values
    assert!(!m.transform(5).unwrap().well_formed());
    // trailing jumps are values left off
    let tr6 = m.transform(6).unwrap().affine().unwrap();
    assert_eq!(
        tr6,
        Affine {
            translation: [5.0, 0.0, 0.0],
            ..Affine::IDENTITY
        }
    );
    assert!(m.transform(7).unwrap().well_formed());
    // no values: the identity
    assert_eq!(m.transform(8).unwrap().affine().unwrap(), Affine::IDENTITY);
    // a jump inside the rotation leaves identity entries: x' = (1, 0, 0)
    let tr9 = m.transform(9).unwrap().affine().unwrap();
    assert_eq!(tr9.apply([1.0, 0.0, 0.0]), [2.0, 2.0, 3.0]);
    assert_eq!(tr9.apply([0.0, 0.0, 1.0]), [1.0, 3.0, 3.0]);
    // shortcuts expand: `1 2r` is the displacement 1 1 1
    let tr10 = m.transform(10).unwrap().affine().unwrap();
    assert_eq!(tr10.translation, [1.0, 1.0, 1.0]);
    assert_eq!(tr10.apply([1.0, 0.0, 0.0]), [1.0, 2.0, 1.0]);
}

#[test]
fn surface_shortcuts_expand_like_mcnp() {
    // MCNP 6.2: `1 s 0 2r 5` is a sphere at the origin, `1 s 1 2j 5` one at
    // (1, 0, 0), `1 sph 1 1i 3 5` one at (1, 2, 3).
    let m = model(
        "1 0 -1 imp:n=1",
        "1 s 0 2r 5\n2 s 1 2j 5\n3 sph 1 1i 3 5\n4 PX 3\n5 s 1 2x",
        "",
    );
    let coeffs = |id| m.surface(id).unwrap().coeffs();
    assert_eq!(coeffs(1), Ok(vec![0.0, 0.0, 0.0, 5.0]));
    assert_eq!(coeffs(2), Ok(vec![1.0, 0.0, 0.0, 5.0]));
    assert_eq!(coeffs(3), Ok(vec![1.0, 2.0, 3.0, 5.0]));
    assert!(m.surface(1).unwrap().well_formed());
    assert!(m.surface(4).unwrap().well_formed());
    let bad = m.surface(5).unwrap();
    assert!(!bad.well_formed());
    let err = coeffs(5).unwrap_err();
    assert_eq!(&bad.text()[err.span], "2x");
    assert!(bad.diagnostics()[0].message.contains("`2x`"));
}

#[test]
fn editing_a_coefficient_behind_a_shortcut_rewrites_the_list() {
    let mut m = model("1 0 -1 imp:n=1", "1 s 0 2r 5 $ ball", "");
    m.surface_mut(1).unwrap().set_coeff(1, 4.0).unwrap();
    assert_eq!(m.surface(1).unwrap().coeffs(), Ok(vec![0.0, 4.0, 0.0, 5.0]));
    assert!(
        m.to_source().contains("1 s 0 4 0 5 $ ball\n"),
        "{}",
        m.to_source()
    );
}

#[test]
fn data_card_heads() {
    let m = model(
        "1 0 -1 imp:n=1",
        "1 SO 5",
        "FMESH14:n imesh 1\n*f4:n,p 1\nsdef pos 0 0 0\nM2 1001 1",
    );
    let cards: Vec<_> = m.data_cards().collect();
    let head = |i: usize| {
        let d = cards[i];
        (
            d.name(),
            d.mnemonic(),
            d.number(),
            d.particle(),
            d.starred(),
        )
    };
    assert_eq!(
        head(0),
        (Some("FMESH14"), Some("FMESH"), Some(14), Some("n"), false)
    );
    assert_eq!(head(1), (Some("f4"), Some("f"), Some(4), Some("n,p"), true));
    assert_eq!(head(2), (Some("sdef"), Some("sdef"), None, None, false));
    assert_eq!(head(3), (Some("M2"), Some("M"), Some(2), None, false));
    assert_eq!(cards[1].values().numbers(), Ok(vec![1.0]));
    assert_eq!(
        cards[2].values().words().collect::<Vec<_>>(),
        ["pos", "0", "0", "0"]
    );
}

#[test]
fn keyword_cards_split_on_their_keywords() {
    const FMESH: [&str; 6] = ["geom", "origin", "imesh", "iints", "out", "tr"];
    let m = model(
        "1 0 -1 imp:n=1",
        "1 SO 5",
        "fmesh14:n GEOM=cyl origin -10 2r imesh -5 2i 10 $ coarse\n     iints 2 2r 1 out=ij\n\
         fmesh24:n imesh 1 IMESH 2\n\
         fmesh34:n 5 imesh 1",
    );
    let cards: Vec<_> = m.data_cards().collect();
    let entries = cards[0].keyword_entries(&FMESH).unwrap();
    let names: Vec<_> = entries.iter().map(|e| FMESH[e.keyword]).collect();
    assert_eq!(names, ["geom", "origin", "imesh", "iints", "out"]);
    assert_eq!(entries[0].name, "GEOM");
    assert_eq!(entries[0].values.text(), "cyl");
    assert_eq!(entries[1].values.numbers(), Ok(vec![-10.0; 3]));
    assert_eq!(entries[2].values.numbers(), Ok(vec![-5.0, 0.0, 5.0, 10.0]));
    assert_eq!(entries[3].values.numbers(), Ok(vec![2.0, 2.0, 2.0, 1.0]));
    assert_eq!(entries[4].values.words().collect::<Vec<_>>(), ["ij"]);
    // a keyword given twice, and a value before any keyword
    assert!(cards[1]
        .keyword_entries(&FMESH)
        .unwrap_err()
        .message
        .contains("IMESH"));
    let err = cards[2].keyword_entries(&FMESH).unwrap_err();
    assert_eq!(&cards[2].text()[err.span], "5");
}

#[test]
fn material_keywords_do_not_break_the_entries() {
    let m = model(
        "1 1 -1 -1 imp:n=1",
        "1 SO 5",
        "m1 1001.80c 2 8016 1 nlib=.80c gas=1\nm2 1001 1 bogus=3\nm3 1001",
    );
    let m1 = m.material(1).unwrap();
    assert_eq!(m1.entries(), vec![("1001.80c", 2.0), ("8016", 1.0)]);
    assert!(m1.well_formed(), "{:?}", m1.diagnostics());
    assert_eq!(m1.keyword("NLIB").unwrap().text(), ".80c");
    assert_eq!(m1.keyword("gas").unwrap().numbers(), Ok(vec![1.0]));
    assert!(m1.keyword("plib").is_none());
    assert!(!m.material(2).unwrap().well_formed());
    assert!(!m.material(3).unwrap().well_formed());
    assert!(m
        .diagnostics()
        .iter()
        .any(|d| d.message.contains("material 3")));
}

#[test]
fn read_cards_are_listed_in_any_block() {
    let m = model(
        "1 0 -1 imp:n=1\nread file=../cells.i noecho\n2 0 1 imp:n=0",
        "1 SO 5\nREAD FILE=surf.i",
        "read file=data/mats.i",
    );
    let files: Vec<_> = m.read_files().into_iter().map(|r| r.path).collect();
    assert_eq!(files, ["../cells.i", "surf.i", "data/mats.i"]);
    // a READ card in the cell block is not a malformed cell
    assert_eq!(m.cells().count(), 2);
    assert_eq!(m.surfaces().count(), 1);
    assert!(m.diagnostics().is_empty(), "{:?}", m.diagnostics());
}

#[test]
fn geometry_terms_carry_parsed_references() {
    let m = cells("1 0 -2.1 +1 #3 #(-1 2.6) imp:n=1\n3 0 1 imp:n=0");
    let c = m.cell(1).unwrap();
    assert!(c.well_formed(), "{:?}", c.diagnostics());
    assert_eq!(
        c.surface_refs(),
        vec![
            SurfaceRef {
                id: 2,
                facet: Some(1),
                negative: true
            },
            SurfaceRef {
                id: 1,
                facet: None,
                negative: false
            },
            SurfaceRef {
                id: 1,
                facet: None,
                negative: true
            },
            SurfaceRef {
                id: 2,
                facet: Some(6),
                negative: false
            },
        ]
    );
    // facets count as their macrobody
    assert_eq!(c.signed_surfaces(), vec![-2, 1, -1, 2]);
    assert_eq!(c.surface_ids(), vec![2, 1, 1, 2]);
    assert_eq!(c.cell_refs(), vec![3]);
    let complement = c.geometry().into_iter().find(|t| t.cell.is_some()).unwrap();
    assert_eq!(complement.cell, Some(3));
    assert_eq!(complement.surface, None);
    assert_eq!(SurfaceRef::parse("-470.1").unwrap().to_string(), "-470.1");
}

#[test]
fn unreadable_geometry_numbers_are_not_well_formed() {
    for (cell, needle) in [
        ("1 0 -1.0 imp:n=1", "`-1.0`"),
        ("1 0 -1e3 imp:n=1", "`-1e3`"),
        ("1 0 -1 #1.5 imp:n=1", "`#1.5`"),
        ("1 0 (-1 imp:n=1", "unclosed"),
        ("1 0 -1) imp:n=1", "unmatched"),
    ] {
        let m = cells(cell);
        let c = m.cell(1).unwrap();
        assert!(!c.well_formed(), "{cell}");
        assert!(
            c.diagnostics().iter().any(|d| d.message.contains(needle)),
            "{cell}: {:?}",
            c.diagnostics()
        );
    }
}

#[test]
fn scalar_parameters() {
    let m = cells(
        "1 1 -1.0 -1 imp:n=1\n\
         2 like 1 but mat=0 rho=1.0-3 imp:p=0 imp:n=2\n\
         3 0 -1 imp:n,p=0.5 lat=2\n\
         4 0 -1 imp:n=1 lat=3 mat=-1 rho=x u=1.5",
    );
    let c2 = m.cell(2).unwrap();
    assert_eq!(c2.material_override(), Ok(Some(0)));
    assert_eq!(c2.density_override(), Ok(Some(1.0e-3)));
    // the right particle, not the first IMP
    assert_eq!(c2.importance("n"), Ok(Some(2.0)));
    assert_eq!(c2.importance("P"), Ok(Some(0.0)));
    assert_eq!(c2.importance("e"), Ok(None));
    assert!(c2.well_formed(), "{:?}", c2.diagnostics());

    let c3 = m.cell(3).unwrap();
    assert_eq!(c3.importance("n"), Ok(Some(0.5)));
    assert_eq!(c3.importance("p"), Ok(Some(0.5)));
    assert_eq!(c3.lattice(), Ok(Some(2)));
    assert_eq!(
        cells("1 0 -1 lat=0 imp:n=1").cell(1).unwrap().lattice(),
        Ok(Some(0))
    );
    assert_eq!(m.cell(1).unwrap().material_override(), Ok(None));

    // absent is `Ok(None)`, unreadable is `Err` with the token's span
    let c4 = m.cell(4).unwrap();
    assert!(!c4.well_formed());
    assert_eq!(&c4.text()[c4.lattice().unwrap_err().span], "3");
    assert_eq!(&c4.text()[c4.material_override().unwrap_err().span], "-1");
    // `x` reads as the next keyword, so `RHO` has no value at all
    assert_eq!(
        c4.density_override().unwrap_err().message,
        "RHO has no value"
    );
    assert_eq!(&c4.text()[c4.universe().unwrap_err().span], "1.5");
    let messages: Vec<String> = c4.diagnostics().into_iter().map(|d| d.message).collect();
    assert_eq!(messages.len(), 4, "{messages:?}");
    assert!(messages.iter().all(|m| m.starts_with("cell 4: ")));
}

#[test]
fn an_importance_given_twice_is_reported() {
    // MCNP stops on a repeated IMP particle, but silently uses the first of
    // two `U`s, and the getters do the same.
    let m = cells("1 0 -1 imp:n=1 imp:n,p=0\n2 0 -1 u=1 U=2 imp:n=1");
    let c1 = m.cell(1).unwrap();
    assert!(!c1.well_formed());
    assert!(c1.diagnostics()[0]
        .message
        .contains("IMP:N is given more than once"));
    let c2 = m.cell(2).unwrap();
    assert!(c2.well_formed());
    assert_eq!(c2.universe(), Ok(Some(1)));
}

#[test]
fn per_card_diagnostics_follow_edits() {
    let mut m = cells("1 0 -1 lat=4 imp:n=1");
    assert_eq!(m.cell(1).unwrap().diagnostics().len(), 1);
    m.cell_mut(1).unwrap().set_param("lat", "1").unwrap();
    let c = m.cell(1).unwrap();
    assert!(c.diagnostics().is_empty(), "{:?}", c.diagnostics());
    assert!(c.well_formed());
}

#[test]
fn duplicate_ids_name_the_card() {
    let m = cells("1 0 -1 imp:n=1\n1 0 1 imp:n=0");
    let d = m
        .diagnostics()
        .iter()
        .find(|d| d.message == "duplicate cell id 1")
        .unwrap();
    assert_eq!(d.severity, Severity::Error);
    assert!(d.slot.is_some());
}

#[test]
fn parse_float_reads_implicit_exponents() {
    assert_eq!(migjorn::parse_float("6.02+23"), Some(6.02e23));
    assert_eq!(migjorn::parse_float("1001.31c"), None);
}

#[test]
fn geometry_expression_tree() {
    use migjorn::Expr;
    let m = cells("1 0 -1 #2 : -2.3 imp:n=1\n2 0 #(1 : -2) imp:n=1\n3 like 1 but imp:n=0");
    let e = m.cell(1).unwrap().geometry_expr().unwrap();
    let Expr::Or(items) = &e else { panic!("{e:?}") };
    assert_eq!(items.len(), 2);
    assert_eq!(e.to_string(), "-1 #2:-2.3");
    assert!(matches!(
        m.cell(2).unwrap().geometry_expr().unwrap(),
        Expr::Not(_)
    ));
    assert!(m.cell(3).unwrap().geometry_expr().is_err());
}

#[test]
fn lines_count_from_the_first_token() {
    let src = "title\nc a comment\n1 0 -1\n     imp:n=1\nc above 2\n2 0 1 imp:n=0\n\n1 SO 5\n\n";
    let m = Model::parse(src);
    for (id, want) in [(1, 3), (2, 6)] {
        let c = m.cell(id).unwrap();
        assert_eq!(c.line(), want, "cell {id}");
        assert_eq!(
            src.lines().nth(want - 1).unwrap().split(' ').next(),
            Some(&*id.to_string())
        );
    }
    assert_eq!(m.surface(1).unwrap().line(), 8);
}

#[test]
fn lines_follow_edits() {
    let mut m = model("1 0 -1\n2 0 1\n3 0 -2", "1 SO 5\n2 SO 6", "");
    // Read first, so a stale table would be visible below.
    assert_eq!(m.cell(3).unwrap().line(), 4);
    assert_eq!(m.surface(2).unwrap().line(), 7);

    // A cell's text grows by a line: everything after it moves down.
    m.cell_mut(1)
        .unwrap()
        .set_text("1 0 -1\n     imp:n=1\n")
        .unwrap();
    assert_eq!(m.cell(2).unwrap().line(), 4);
    assert_eq!(m.cell(3).unwrap().line(), 5);

    // Inserted and removed cards.
    m.add_cell("4 0 -2 imp:n=1").unwrap();
    assert_eq!(m.cell(4).unwrap().line(), 6);
    assert_eq!(m.surface(1).unwrap().line(), 8);
    assert!(m.cell_mut(2).unwrap().remove());
    assert_eq!(m.cell(3).unwrap().line(), 4);
    assert_eq!(m.surface(2).unwrap().line(), 8);

    // A renumber that lengthens ids changes no line.
    m.renumber(IdKind::Cell, |i| i + 1000);
    assert_eq!(m.cell(1003).unwrap().line(), 4);

    // Every line agrees with the text.
    let src = m.to_source();
    for c in m.cells() {
        let line = src.lines().nth(c.line() - 1).unwrap();
        assert!(line.starts_with(&c.id().unwrap().to_string()), "{line}");
    }
}

#[test]
fn cell_parameters_on_data_cards_are_found() {
    let plain = model("1 0 -1 imp:n=1", "1 SO 5", "m1 1001 1\ntr1 0 0 1\nimp:p 1");
    // `imp:p` is a cell-parameter data card too
    assert_eq!(plain.cell_parameter_cards().count(), 1);
    let none = model("1 0 -1 imp:n=1", "1 SO 5", "m1 1001 1\ntr1 0 0 1\nmode n");
    assert_eq!(none.cell_parameter_cards().count(), 0);
    let all = model(
        "1 0 -1",
        "1 SO 5",
        "imp:n 1\nu 0\n*fill 0\ntrcl 0\nlat 0\nread file=x.i\n#  imp:n\n   1",
    );
    let names: Vec<_> = all
        .cell_parameter_cards()
        .map(|d| d.name().map(str::to_owned))
        .collect();
    assert_eq!(names.len(), 7, "{names:?}");
    // a vertical card with only weight windows does not change the cell cards
    let wwn = model(
        "1 0 -1",
        "1 SO 5",
        "#  wwn1:n  wwn2:n
   1 1",
    );
    assert_eq!(wwn.cell_parameter_cards().count(), 0);
}

#[test]
fn validate_follows_lattice_fill_arrays() {
    let m = cells(
        "1 0 -1 fill=1 imp:n=1\n2 0 -1 u=1 lat=1 fill=0:1 0:0 0:0 2 -3 imp:n=1\n3 0 -1 u=2 imp:n=1",
    );
    let problems: Vec<String> = m.validate().iter().map(ToString::to_string).collect();
    assert_eq!(problems, ["cell 2: fill references undefined universe 3"]);
    // extract_cells pulls array universes in too
    assert_eq!(m.extract_cells(&[1]).cells().count(), 3);
}

#[test]
fn renumber_universes_reaches_into_arrays() {
    let mut m = cells(
        "1 0 -1 fill=1 imp:n=1\n2 0 -1 u=1 lat=1 fill=0:1 0:0 0:0 2 1 imp:n=1\n3 0 -1 u=2 imp:n=1",
    );
    m.renumber(IdKind::Universe, |u| u * 10);
    assert_eq!(
        m.cell(2).unwrap().fill().unwrap().unwrap().universes(),
        [20, 10]
    );
    assert_eq!(m.cell(3).unwrap().universe(), Ok(Some(20)));
}
