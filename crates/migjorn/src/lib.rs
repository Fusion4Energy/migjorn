//! `migjorn` — a fast, lossless MCNP input parser and editor.
//!
//! Parse a model, read it as typed cells, surfaces, materials, transforms and
//! data cards, edit it, and write it back byte-for-byte identical except where
//! you changed it.
//!
//! ```
//! use migjorn::IdKind;
//!
//! let mut model = migjorn::parse("t\n1 1 -1.0 -1 imp:n=1\n\n1 SO 5\n\nm1 1001 1\n");
//! assert_eq!(model.cell(1).unwrap().material(), Some(1));
//! assert_eq!(model.surface(1).unwrap().coeffs().unwrap(), [5.0]);
//!
//! model.cell_mut(1).unwrap().set_density(-2.5).unwrap();
//! model.renumber(IdKind::Surface, |id| id + 100); // definitions and references
//! assert_eq!(model.to_source(), "t\n1 1 -2.5 -101 imp:n=1\n\n101 SO 5\n\nm1 1001 1\n");
//! ```
//!
//! # The shape of the API
//!
//! - [`Model`] owns the cards. Look one up by id ([`Model::cell`]) or walk a
//!   family in file order ([`Model::cells`]).
//! - A view ([`Cell`], [`Surface`], [`Material`], [`Transform`], [`DataCard`])
//!   is a `Copy` handle that reads the card on demand, so it always reflects
//!   the latest edit. Every card has a stable `slot`; [`Model::cell_at`] and
//!   the like resolve one again later.
//! - A mutable handle ([`CellMut`], [`SurfaceMut`], ...) edits one card:
//!   [`Model::cell_mut`], or what [`Model::add_cell`] returns. Each edit
//!   splices that card's own text; nothing is reparsed.
//! - Whole-model operations live on [`Model`]: [`Model::renumber`],
//!   [`Model::validate`], [`Model::extract_cells`], [`Model::merge`].
//! - Reads that can fail return [`ReadError`], with the span in the card's
//!   text; edits that can fail return [`EditError`].
//! - Values are read the way MCNP reads them: shortcuts (`2R`, `3I`, `1.5M`,
//!   `2ILOG`, `J`) are expanded ([`Values`]), and transforms are built into an
//!   [`Affine`] map with MCNP's conventions.
//!
//! The core invariants — losslessness, recoverability, no whole-file reparse on
//! any edit, and consistent reads — are described in
//! `docs/01-goals-and-invariants.md`.
//!
//! # Composing many models in one process
//!
//! `migjorn` parallelizes some of its own internal work (parsing, index
//! construction) on the global rayon pool, sized off `num_cpus` by default. A
//! caller that itself parses many models in parallel — one rayon task per
//! file, as `gitronics::load_fillers` does — ends up nesting migjorn's
//! internal fan-out inside its own, which mostly just burns kernel time
//! waking and parking threads rather than doing useful work. If your process
//! does file-level parallelism over `migjorn` calls, cap the pool once at
//! startup rather than accepting the default:
//!
//! ```no_run
//! rayon::ThreadPoolBuilder::new().num_threads(8).build_global().unwrap();
//! ```
//!
//! or set `RAYON_NUM_THREADS`. See `docs/05-parallelism-overhead.md` for the
//! measurements behind this.

mod affine;
mod cell;
mod compose;
mod data;
mod diagnostic;
mod edit;
mod expr;
mod handle;
mod model;
mod param;
mod refs;
mod renumber;
mod scan;
mod surface;
mod tally;
mod universe;
mod values;
mod vectors;
mod view;

pub use affine::Affine;
pub use cell::{CellParam, GeometryTerm, GeometryTermKind, SurfaceRef};
pub use compose::{Collision, IdKind, Problem};
pub use diagnostic::{Diagnostic, ReadError, Severity};
pub use edit::EditError;
pub use expr::Expr;
pub use handle::{CellMut, DataCardMut, MaterialMut, SurfaceMut, TransformMut};
pub use model::{Model, ReadFile};
pub use param::{Fill, FillEntry, TransformSpec};
pub use renumber::Unfollowed;
pub use scan::parse_float;
pub use tally::{BinRef, TallyBin};
pub use universe::{Placement, UniverseGraph};
pub use values::{KeywordEntry, Values};
pub use view::{Cell, DataCard, Material, Surface, Transform};

pub use migjorn_syntax::CardKind;

/// The lossless syntax layer the typed API is built on: the per-card CST
/// ([`syntax::Cst`], [`syntax::Card`]), its tokens and their kinds. Reach for
/// it through [`Model::cst`] or a view's `card()` for reads the typed getters
/// do not cover; it changes more freely than the typed API.
pub use migjorn_syntax as syntax;

/// Parse MCNP source text. Never fails: what cannot be read is reported in
/// [`Model::diagnostics`], and the text still round-trips.
pub fn parse(src: &str) -> Model {
    Model::parse(src)
}
