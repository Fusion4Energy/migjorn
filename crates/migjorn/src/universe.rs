//! The universe structure: which cells belong to and fill which universe,
//! and which universes the top level reaches.
//!
//! Read from the cell cards alone, the same as the [`Cell`] getters, with
//! one addition: a `LIKE n BUT` cell takes `U`, `FILL`, `TRCL` and `LAT`
//! from its base unless it sets them itself, as MCNP does. `U`/`FILL`/
//! `TRCL`/`LAT` given on data cards are not read; [`UniverseGraph::data_cards`]
//! names them so a caller knows the graph may be incomplete.
//!
//! What this does not do is count instances or give each one a global
//! transform. A lattice repeats its fill until the cell holding it clips the
//! lattice, so its instance count depends on geometry; and a universe placed
//! in k places, nested inside another placed in m, has k·m global
//! transforms. Compose them along a path with [`crate::Affine::then`].

use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;

use crate::diagnostic::ReadError;
use crate::model::Model;
use crate::param::{Fill, TransformSpec};
use crate::view::Cell;

/// One cell filling a universe.
#[derive(Debug, Clone, PartialEq)]
pub struct Placement {
    /// The cell whose `FILL` names the universe.
    pub cell: i64,
    /// The universe that cell belongs to; `0` for the top level.
    pub parent: i64,
    /// Whether that cell is a lattice (`LAT=1` or `2`). Its fill then repeats
    /// an unknown number of times (see the module docs).
    pub lattice: bool,
    /// The fill's own transform: `FILL=u (…)`, or for a lattice array the
    /// transform of the elements that name this universe. An array naming
    /// one universe with several transforms gives one placement per
    /// distinct transform.
    pub transform: Option<TransformSpec>,
    /// The filling cell's `TRCL`, which moves its fill along with it: the
    /// placement in the parent's frame is `transform`, then `trcl`.
    pub trcl: Option<TransformSpec>,
}

/// The universe structure of a model; see [`Model::universe_graph`].
#[derive(Debug, Clone, Default)]
pub struct UniverseGraph {
    members: BTreeMap<i64, Vec<i64>>,
    fills: BTreeMap<i64, Vec<Placement>>,
    unread: Vec<(i64, ReadError)>,
    data_cards: Vec<String>,
}

impl UniverseGraph {
    /// Every universe that has cells or is filled, ascending; `0`, the top
    /// level, included.
    pub fn universes(&self) -> Vec<i64> {
        let mut u: Vec<i64> = self
            .members
            .keys()
            .chain(self.fills.keys())
            .copied()
            .collect();
        u.sort_unstable();
        u.dedup();
        u
    }

    /// The ids of the cells in universe `u` (`0`: the top level), in file
    /// order.
    pub fn cells(&self, u: i64) -> &[i64] {
        self.members.get(&u).map_or(&[], Vec::as_slice)
    }

    /// The cells that fill universe `u`, in file order. Empty for a universe
    /// nothing fills, the top level included.
    pub fn placements(&self, u: i64) -> &[Placement] {
        self.fills.get(&u).map_or(&[], Vec::as_slice)
    }

    /// The universes reachable from the top level through fills, ascending,
    /// `0` included. A universe filled only from an unreachable one is
    /// unreachable too.
    pub fn reachable(&self) -> Vec<i64> {
        let mut children: FxHashMap<i64, Vec<i64>> = FxHashMap::default();
        for (&u, placements) in &self.fills {
            for p in placements {
                children.entry(p.parent).or_default().push(u);
            }
        }
        let mut seen: FxHashSet<i64> = FxHashSet::default();
        seen.insert(0);
        let mut stack = vec![0];
        while let Some(u) = stack.pop() {
            for &c in children.get(&u).into_iter().flatten() {
                if seen.insert(c) {
                    stack.push(c);
                }
            }
        }
        let mut out: Vec<i64> = seen.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// The universes that have cells but are not reachable from the top
    /// level, ascending: in the input, but never placed in the geometry.
    pub fn unreachable(&self) -> Vec<i64> {
        let reachable: FxHashSet<i64> = self.reachable().into_iter().collect();
        self.members
            .keys()
            .filter(|u| !reachable.contains(u))
            .copied()
            .collect()
    }

    /// Cells left out because a value the graph needs could not be read:
    /// `U`, `FILL`, `TRCL` or `LAT`, or a `LIKE n BUT` base that is missing,
    /// unreadable or circular. With the cell's id, in file order.
    pub fn unread(&self) -> &[(i64, ReadError)] {
        &self.unread
    }

    /// The names of the data cards that set `U`, `FILL`, `TRCL` or `LAT`
    /// (a vertical-format block is `#`, and a `READ` card may bring any of
    /// them in). The graph does not read them, so when this is not empty it
    /// may be incomplete.
    pub fn data_cards(&self) -> &[String] {
        &self.data_cards
    }
}

/// What one cell card says itself; `None` where it is silent.
struct Own {
    id: i64,
    like: Option<i64>,
    universe: Option<i64>,
    fill: Option<Fill>,
    trcl: Option<TransformSpec>,
    lattice: Option<u8>,
}

fn own(cell: &Cell<'_>, id: i64) -> Result<Own, ReadError> {
    Ok(Own {
        id,
        like: cell.like(),
        universe: cell.universe()?,
        fill: cell.fill()?,
        trcl: cell.trcl()?,
        lattice: cell.lattice()?,
    })
}

impl Model {
    /// The universe structure: each universe's cells, the cells that fill
    /// it and with which transforms, and which universes the top level
    /// reaches. One pass over the cell cards. See [`UniverseGraph`] for what
    /// it reads and what it leaves out.
    pub fn universe_graph(&self) -> UniverseGraph {
        let mut graph = UniverseGraph {
            data_cards: self
                .structure_cards()
                .map(|c| c.name().unwrap_or("#").to_owned())
                .collect(),
            ..UniverseGraph::default()
        };

        // What each cell says, then, for a LIKE cell, what it inherits.
        let cells: Vec<(i64, Result<Own, ReadError>)> = self
            .cells()
            .filter_map(|cell| cell.id().map(|id| (id, own(&cell, id))))
            .collect();
        let by_id: FxHashMap<i64, &Own> = cells
            .iter()
            .filter_map(|(id, o)| Some((*id, o.as_ref().ok()?)))
            .collect();

        for (id, c) in &cells {
            let c = match c {
                Ok(c) => c,
                Err(e) => {
                    graph.unread.push((*id, e.clone()));
                    continue;
                }
            };
            let (mut universe, mut fill, mut trcl, mut lattice) =
                (c.universe, c.fill.as_ref(), c.trcl.as_ref(), c.lattice);
            // Follow the LIKE chain, filling in what is still unset.
            let mut chain = vec![c.id];
            let mut base = c.like;
            let mut problem = None;
            while let Some(b) = base {
                if chain.contains(&b) {
                    problem = Some(format!("LIKE chain from cell {} is circular", c.id));
                    break;
                }
                let Some(o) = by_id.get(&b) else {
                    problem = Some(if cells.iter().any(|(id, _)| *id == b) {
                        format!("LIKE base cell {b} cannot be read")
                    } else {
                        format!("LIKE base cell {b} is not defined")
                    });
                    break;
                };
                universe = universe.or(o.universe);
                fill = fill.or(o.fill.as_ref());
                trcl = trcl.or(o.trcl.as_ref());
                lattice = lattice.or(o.lattice);
                chain.push(b);
                base = o.like;
            }
            if let Some(message) = problem {
                graph.unread.push((c.id, ReadError::new(message, 0..0)));
                continue;
            }

            let parent = universe.unwrap_or(0);
            graph.members.entry(parent).or_default().push(c.id);
            let Some(fill) = fill else { continue };
            let lattice = matches!(lattice, Some(1 | 2));
            // Transforms already placed, per universe: an array can name
            // thousands of universes, but each with few transforms.
            let mut seen: FxHashMap<i64, Vec<Option<&TransformSpec>>> = FxHashMap::default();
            let entries: Vec<(i64, Option<&TransformSpec>)> = match fill {
                Fill::Single {
                    universe,
                    transform,
                } => vec![(*universe, transform.as_ref())],
                Fill::Array { entries, .. } => entries
                    .iter()
                    .map(|e| (e.universe, e.transform.as_ref()))
                    .collect(),
            };
            for (u, transform) in entries {
                // The sign of an array entry is a hint, not part of the id;
                // `0` is an element that does not exist, and a lattice
                // element naming the lattice's own universe holds the
                // lattice cell's material, not a fill.
                let u = u.abs();
                if u == 0 || (lattice && u == parent) {
                    continue;
                }
                let placed = seen.entry(u).or_default();
                if placed.contains(&transform) {
                    continue;
                }
                placed.push(transform);
                graph.fills.entry(u).or_default().push(Placement {
                    cell: c.id,
                    parent,
                    lattice,
                    transform: transform.cloned(),
                    trcl: trcl.cloned(),
                });
            }
        }
        graph
    }
}
