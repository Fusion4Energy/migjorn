//! `Model::universe_graph`: membership, placements, reachability.

use migjorn::{Model, TransformSpec};

fn model(cells: &str, data: &str) -> Model {
    Model::parse(&format!("t\n{cells}\n\n1 so 5\n\n{data}\n"))
}

#[test]
fn fills_membership_and_reachability() {
    let m = model(
        "\
1 0 -1 fill=1 (5)
2 0 -1 fill=2 trcl=(1 2 3)
3 0 1
10 0 -1 u=1
11 0 -1 u=2 fill=3
12 0 -1 u=2
20 0 -1 u=7 fill=8
21 0 -1 u=8",
        "tr5 0 0 1",
    );
    let g = m.universe_graph();
    assert_eq!(g.universes(), [0, 1, 2, 3, 7, 8]);
    assert_eq!(g.cells(0), [1, 2, 3]);
    assert_eq!(g.cells(2), [11, 12]);
    assert!(g.cells(3).is_empty(), "filled, but has no cells");

    let p = &g.placements(1)[0];
    assert_eq!((p.cell, p.parent, p.lattice), (1, 0, false));
    assert_eq!(p.transform, Some(TransformSpec::Number(5)));
    assert_eq!(p.trcl, None);
    let p = &g.placements(2)[0];
    assert_eq!(p.transform, None);
    assert!(
        matches!(&p.trcl, Some(TransformSpec::Inline { values, .. }) if values == &[1.0, 2.0, 3.0])
    );
    assert_eq!(g.placements(3)[0].parent, 2);
    assert!(g.placements(0).is_empty());

    // 7 is never filled, and 8 only from 7.
    assert_eq!(g.reachable(), [0, 1, 2, 3]);
    assert_eq!(g.unreachable(), [7, 8]);
    assert!(g.unread().is_empty());
    assert!(g.data_cards().is_empty());
}

#[test]
fn lattice_arrays_place_each_universe_and_transform_once() {
    let m = model(
        "\
1 0 -1 fill=2
10 0 -1 u=2 lat=1 fill=0:4 0:0 0:0 2 5 5 6 (1 0 0) 0
11 0 -1 u=5
12 0 -1 u=6",
        "",
    );
    let g = m.universe_graph();
    // The element naming the lattice's own universe 2 is not a fill, nor is 0.
    assert!(g.placements(2).iter().all(|p| p.cell == 1));
    assert_eq!(g.placements(5).len(), 1);
    let p = &g.placements(5)[0];
    assert_eq!(
        (p.cell, p.parent, p.lattice, &p.transform),
        (10, 2, true, &None)
    );
    assert!(g.placements(6)[0].transform.is_some());
    assert_eq!(g.reachable(), [0, 2, 5, 6]);
}

#[test]
fn like_cells_inherit_what_they_do_not_set() {
    let m = model(
        "\
1 0 -1 fill=1
2 like 1 but trcl=(0 0 10)
3 like 1 but fill=2
4 like 3 but u=9
10 0 -1 u=1
11 0 -1 u=2",
        "",
    );
    let g = m.universe_graph();
    let by_cell = |u: i64| -> Vec<i64> { g.placements(u).iter().map(|p| p.cell).collect() };
    assert_eq!(by_cell(1), [1, 2]);
    assert_eq!(by_cell(2), [3, 4]);
    assert!(g.placements(1)[1].trcl.is_some());
    assert_eq!(g.placements(2)[1].parent, 9);
    assert_eq!(g.cells(9), [4]);
    assert_eq!(g.unreachable(), [9]);
}

#[test]
fn what_cannot_be_read_is_reported_not_guessed() {
    let m = model(
        "\
1 0 -1 fill=1
2 0 -1 fill=0:1 0:0 0:0 1
3 like 2 but imp:n=1
4 like 99 but imp:n=1
5 like 6 but imp:n=1
6 like 5 but imp:n=1
10 0 -1 u=1",
        "",
    );
    let g = m.universe_graph();
    let unread: Vec<i64> = g.unread().iter().map(|(id, _)| *id).collect();
    assert_eq!(unread, [2, 3, 4, 5, 6]);
    assert!(g.unread()[1].1.message.contains("cannot be read"));
    assert!(g.unread()[2].1.message.contains("not defined"));
    assert!(g.unread()[3].1.message.contains("circular"));
    assert_eq!(g.cells(0), [1]);
}

#[test]
fn data_cards_that_set_the_structure_are_named() {
    let m = model("1 0 -1\n2 0 1", "imp:n 1 0\nu 0 3");
    assert_eq!(m.universe_graph().data_cards(), ["u"]);
    let m = model("1 0 -1\n2 0 1", "imp:n 1 0");
    assert!(m.universe_graph().data_cards().is_empty());
}
