//! Ad hoc verification that renumbering follows every reference, against MCNP.
//!
//! Renumbers every family of ids in an input with a nonlinear map (each family
//! reversed, with uneven gaps, so `nI` shortcuts over ids must be expanded) and
//! writes the result. Running MCNP on both files must give the same tallies:
//! a reference the renumber missed either fails MCNP's input checks or moves a
//! tally bin, a source cell or a mesh transform. Prints what `validate` and the
//! renumbers report.
//!
//! Not part of the crate's public surface or test suite — run directly:
//!   cargo run -p migjorn --example verify_renumber -- in.i out.i

use migjorn::{IdKind, Model};
use std::collections::HashMap;

/// `ids` reversed onto `base + 3k²`: order reversed, gaps uneven.
fn scramble(mut ids: Vec<i64>, base: i64) -> HashMap<i64, i64> {
    ids.sort_unstable();
    ids.dedup();
    let n = ids.len() as i64;
    ids.into_iter()
        .enumerate()
        .map(|(i, id)| (id, base + 3 * (n - i as i64).pow(2)))
        .collect()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (input, output) = (args.next().expect("input"), args.next().expect("output"));
    let mut m = Model::parse(&std::fs::read_to_string(&input).unwrap());

    for p in m.validate() {
        println!("before: {p}");
    }
    let tallies: Vec<i64> = m
        .data_cards()
        .filter(|d| {
            d.mnemonic()
                .is_some_and(|m| m.eq_ignore_ascii_case("f") || m.eq_ignore_ascii_case("fmesh"))
        })
        .filter_map(|d| d.number())
        .collect();
    let maps = [
        (
            IdKind::Cell,
            scramble(m.cells().filter_map(|c| c.id()).collect(), 100),
        ),
        (
            IdKind::Surface,
            scramble(m.surfaces().filter_map(|s| s.id()).collect(), 300),
        ),
        (
            IdKind::Material,
            scramble(m.materials().filter_map(|x| x.id()).collect(), 20),
        ),
        (
            IdKind::Transform,
            scramble(m.transforms().filter_map(|t| t.id()).collect(), 40),
        ),
        (IdKind::Universe, scramble(m.universe_ids(), 60)),
        // A tally keeps its last digit (its type) and its order.
        (
            IdKind::Tally,
            tallies.iter().map(|&t| (t, t + 100)).collect(),
        ),
    ];
    for (kind, map) in maps {
        println!("{kind}: {map:?}");
        for u in m.renumber(kind, |id| *map.get(&id).unwrap_or(&id)) {
            println!("  unfollowed: {u}");
        }
    }
    for p in m.validate() {
        println!("after: {p}");
    }
    std::fs::write(&output, m.to_source()).unwrap();
}
