//! PyO3 bindings: the `migjorn` Python extension.
//!
//! Handles (`Cell`, `Surface`, ...) are live and cheap — each is a shared
//! reference to the one `Model` plus the stable `slot` of its card, exactly the
//! Rust design. `model.cell(7)` always resolves against current state; a handle
//! to a card you `remove()` raises on use. Nothing here reparses the file.
//!
//! The model is shared through `Rc<RefCell<..>>`: every access happens under the
//! GIL, so a single-threaded interior-mutability cell is enough and avoids lock
//! overhead. The classes are therefore `unsendable`.
//!
//! Value objects (`Fill`, `TransformSpec`, `Affine`, `KeywordEntry`,
//! `TallyBin`, ...) are plain copies: changing one changes nothing until it
//! is assigned back.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use pyo3::create_exception;
use pyo3::exceptions::{PyAttributeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyString};

use migjorn_core::{CardKind, EditError, IdKind};

type Shared = Rc<RefCell<migjorn_core::Model>>;

create_exception!(
    migjorn,
    MergeError,
    PyValueError,
    "Raised by Model.merge on a shared cell/surface/material/transform id."
);

create_exception!(
    migjorn,
    ReadError,
    PyValueError,
    "A value on a card cannot be read: the message names the problem."
);

fn removed() -> PyErr {
    PyValueError::new_err("handle refers to a card that has been removed")
}

fn edit_err(e: EditError) -> PyErr {
    PyValueError::new_err(e.to_string())
}

fn read_err(e: migjorn_core::ReadError) -> PyErr {
    ReadError::new_err(e.message)
}

/// Render an `Option<i64>` the way a Python repr would: the int, or `None`.
fn py_opt_i64(v: Option<i64>) -> String {
    match v {
        Some(n) => n.to_string(),
        None => "None".to_owned(),
    }
}

fn diagnostic(d: &migjorn_core::Diagnostic) -> Diagnostic {
    Diagnostic {
        severity: match d.severity {
            migjorn_core::Severity::Error => "error",
            migjorn_core::Severity::Warning => "warning",
        }
        .to_owned(),
        message: d.message.clone(),
        start: d.span.start,
        end: d.span.end,
    }
}

/// The names of data cards, as written (`#` for a vertical-format block).
fn card_names(cards: &[migjorn_core::DataCard<'_>]) -> Vec<String> {
    cards
        .iter()
        .map(|c| c.name().unwrap_or("#").to_owned())
        .collect()
}

/// Warn that a new cell or surface has no entry in the cards that hold one
/// per cell or surface: they are left as they are.
fn warn_entries(py: Python<'_>, what: &str, names: &[String]) -> PyResult<()> {
    let message = format!(
        "the new {what} has no entry in {}, which hold one per {what} by position; \
         add its entries (the {what}s after it now read their neighbour's)",
        names.join(", ")
    );
    let message = std::ffi::CString::new(message).expect("no NUL in card names");
    PyErr::warn(
        py,
        &py.get_type::<pyo3::exceptions::PyUserWarning>(),
        &message,
        1,
    )
}

/// Add a cell, appended or after cell `after`, without any warning.
fn add_cell_unchecked(this: &Model, text: &str, after: Option<i64>) -> PyResult<Cell> {
    let mut m = this.inner.borrow_mut();
    let slot = match after {
        Some(id) => {
            let anchor = m
                .cell(id)
                .ok_or_else(|| PyValueError::new_err(format!("no cell {id} to add after")))?
                .slot();
            m.insert_card_after(anchor, CardKind::Cell, text)
        }
        None => m.add_cell(text).map(|h| h.slot()),
    }
    .map_err(edit_err)?;
    Ok(Cell {
        inner: this.inner.clone(),
        slot,
    })
}

fn id_kind(kind: &str) -> PyResult<IdKind> {
    Ok(match kind.to_ascii_lowercase().trim_end_matches('s') {
        "cell" => IdKind::Cell,
        "surface" => IdKind::Surface,
        "material" => IdKind::Material,
        "transform" => IdKind::Transform,
        "universe" => IdKind::Universe,
        "tally" | "tallie" => IdKind::Tally,
        _ => {
            return Err(PyValueError::new_err(format!(
                "unknown id kind {kind:?}; expected \"cell\", \"surface\", \"material\", \
                 \"transform\", \"universe\" or \"tally\""
            )))
        }
    })
}

/// The MCNP text of a value given from Python: a `str` as it is, an `int`
/// or a `float` as a number.
fn value_text(value: &Bound<'_, PyAny>) -> PyResult<String> {
    if value.is_instance_of::<PyString>() {
        return value.extract();
    }
    if value.is_instance_of::<PyBool>() {
        return Err(PyTypeError::new_err(
            "expected a str, int or float, not a bool",
        ));
    }
    if value.is_instance_of::<PyInt>() {
        return Ok(value.extract::<i64>()?.to_string());
    }
    if value.is_instance_of::<PyFloat>() {
        return Ok(number_text(value.extract::<f64>()?));
    }
    Err(PyTypeError::new_err(format!(
        "expected a str, int or float, not {}",
        value.get_type().name()?
    )))
}

/// A float as the core writes one: shortest round-trip, with an exponent
/// only for very small or large magnitudes.
fn number_text(v: f64) -> String {
    let a = v.abs();
    if a != 0.0 && a.is_finite() && !(1e-4..1e15).contains(&a) {
        format!("{v:e}")
    } else {
        format!("{v}")
    }
}

/// The error for assigning a handle's `id`: the two ways to change an id do
/// different things, so the caller picks one.
fn id_assignment(kind: &str) -> PyErr {
    PyAttributeError::new_err(format!(
        "{kind}.id cannot be assigned: model.renumber(\"{kind}\", {{old: new}}) moves the id \
         and every reference to it; {kind}.set_id(new) changes this card only"
    ))
}

/// The slot to insert after, checked to be a card `is` accepts.
fn anchor_slot(
    m: &migjorn_core::Model,
    after: i64,
    what: &str,
    find: impl Fn(&migjorn_core::Model, i64) -> Option<u32>,
) -> PyResult<u32> {
    find(m, after).ok_or_else(|| PyValueError::new_err(format!("no {what} {after} to add after")))
}

/// Insert `text` as a data card after `anchor`, keeping it only if `is`
/// accepts the new card.
fn insert_data_card_after(
    m: &mut migjorn_core::Model,
    anchor: u32,
    text: &str,
    what: &str,
    is: impl Fn(&migjorn_core::Model, u32) -> bool,
) -> PyResult<u32> {
    let slot = m
        .insert_card_after(anchor, CardKind::Data, text)
        .map_err(edit_err)?;
    if is(m, slot) {
        Ok(slot)
    } else {
        m.remove_card(slot);
        Err(PyValueError::new_err(format!(
            "`{}` is not {what}",
            text.trim()
        )))
    }
}

/// The read and edit helpers every handle class shares: resolve the slot as
/// the right kind of card, then read through the view or edit through the
/// mutable handle.
macro_rules! handle_impl {
    ($name:ident, $at:ident, $mut_at:ident, $view:ty, $handle:ty) => {
        impl $name {
            fn read<T>(&self, f: impl FnOnce($view) -> T) -> PyResult<T> {
                let m = self.inner.borrow();
                let v = m.$at(self.slot).ok_or_else(removed)?;
                Ok(f(v))
            }

            fn edit<T>(&self, f: impl FnOnce(&mut $handle) -> Result<T, EditError>) -> PyResult<T> {
                let mut m = self.inner.borrow_mut();
                let mut h = m.$mut_at(self.slot).ok_or_else(removed)?;
                f(&mut h).map_err(edit_err)
            }

            fn remove_card(&self) -> bool {
                let mut m = self.inner.borrow_mut();
                m.$mut_at(self.slot).is_some_and(|h| h.remove())
            }

            fn source_text(&self) -> PyResult<String> {
                self.read(|v| v.text().to_owned())
            }

            fn card_diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
                self.read(|v| v.diagnostics().iter().map(diagnostic).collect())
            }

            /// Handles are equal when they are onto the same card of the
            /// same model.
            fn same_card(&self, other: &Bound<'_, PyAny>) -> bool {
                other.downcast::<$name>().is_ok_and(|o| {
                    let o = o.borrow();
                    Rc::ptr_eq(&self.inner, &o.inner) && self.slot == o.slot
                })
            }

            fn card_hash(&self) -> u64 {
                let model = Rc::as_ptr(&self.inner) as usize as u64;
                model.rotate_left(32) ^ u64::from(self.slot)
            }
        }
    };
}

// ===========================================================================
// Model
// ===========================================================================

/// A parsed MCNP model: lossless, typed access, cheap iterative editing.
#[pyclass(unsendable, module = "migjorn")]
struct Model {
    inner: Shared,
}

impl Model {
    fn wrap(model: migjorn_core::Model) -> Model {
        Model {
            inner: Rc::new(RefCell::new(model)),
        }
    }

    /// The slot of a data-card handle of this model, to insert after.
    fn data_anchor(&self, after: &Bound<'_, PyAny>) -> PyResult<u32> {
        let (inner, slot) = if let Ok(h) = after.downcast::<DataCard>() {
            let h = h.borrow();
            (h.inner.clone(), h.slot)
        } else if let Ok(h) = after.downcast::<Material>() {
            let h = h.borrow();
            (h.inner.clone(), h.slot)
        } else if let Ok(h) = after.downcast::<Transform>() {
            let h = h.borrow();
            (h.inner.clone(), h.slot)
        } else {
            return Err(PyTypeError::new_err(
                "after= takes a DataCard, Material or Transform of this model",
            ));
        };
        if !Rc::ptr_eq(&inner, &self.inner) {
            return Err(PyValueError::new_err("after= is a card of another model"));
        }
        if self.inner.borrow().data_card_at(slot).is_none() {
            return Err(removed());
        }
        Ok(slot)
    }

    fn handle<T>(&self, slot: u32, make: impl FnOnce(Shared, u32) -> T) -> T {
        make(self.inner.clone(), slot)
    }
}

#[pymethods]
impl Model {
    #[new]
    fn new(text: &str) -> Self {
        Model::wrap(migjorn_core::Model::parse(text))
    }

    #[staticmethod]
    fn from_file(path: PathBuf) -> PyResult<Model> {
        let text = std::fs::read_to_string(&path)?;
        Ok(Model::new(&text))
    }

    #[staticmethod]
    fn from_data_cards(text: &str) -> Model {
        Model::wrap(migjorn_core::Model::from_data_cards(text))
    }

    fn to_source(&self) -> String {
        self.inner.borrow().to_source()
    }

    /// Write straight to `path`, one card at a time, instead of building the
    /// whole source as one Python string first.
    fn save(&self, path: PathBuf) -> PyResult<()> {
        let file = std::fs::File::create(&path)?;
        let mut w = std::io::BufWriter::new(file);
        self.inner.borrow().write_source(&mut w)?;
        std::io::Write::flush(&mut w)?;
        Ok(())
    }

    /// An independent copy: editing one leaves the other as it was.
    fn copy(&self) -> Model {
        Model::wrap(self.inner.borrow().clone())
    }
    fn __copy__(&self) -> Model {
        self.copy()
    }
    fn __deepcopy__(&self, _memo: &Bound<'_, PyAny>) -> Model {
        self.copy()
    }
    /// Pickled as its source text, which parses back to the same model.
    fn __reduce__(slf: &Bound<'_, Self>) -> PyResult<(PyObject, (String,))> {
        let source = slf.borrow().inner.borrow().to_source();
        Ok((slf.get_type().into_any().unbind(), (source,)))
    }

    #[getter]
    fn diagnostics(&self) -> Vec<Diagnostic> {
        self.inner
            .borrow()
            .diagnostics()
            .iter()
            .map(diagnostic)
            .collect()
    }

    #[getter]
    fn title(&self) -> Option<String> {
        self.inner.borrow().title().map(str::to_owned)
    }
    #[setter]
    fn set_title(&self, value: &str) {
        self.inner.borrow_mut().set_title(value);
    }

    #[getter]
    fn num_cells(&self) -> usize {
        self.inner.borrow().cells().count()
    }
    #[getter]
    fn num_surfaces(&self) -> usize {
        self.inner.borrow().surfaces().count()
    }
    #[getter]
    fn num_materials(&self) -> usize {
        self.inner.borrow().materials().count()
    }
    #[getter]
    fn num_transforms(&self) -> usize {
        self.inner.borrow().transforms().count()
    }

    fn cell(&self, id: i64) -> Option<Cell> {
        let slot = self.inner.borrow().cell(id)?.slot();
        Some(self.handle(slot, |inner, slot| Cell { inner, slot }))
    }
    fn surface(&self, id: i64) -> Option<Surface> {
        let slot = self.inner.borrow().surface(id)?.slot();
        Some(self.handle(slot, |inner, slot| Surface { inner, slot }))
    }
    fn material(&self, id: i64) -> Option<Material> {
        let slot = self.inner.borrow().material(id)?.slot();
        Some(self.handle(slot, |inner, slot| Material { inner, slot }))
    }
    fn transform(&self, id: i64) -> Option<Transform> {
        let slot = self.inner.borrow().transform(id)?.slot();
        Some(self.handle(slot, |inner, slot| Transform { inner, slot }))
    }

    fn cells(&self) -> Vec<Cell> {
        let slots: Vec<u32> = self.inner.borrow().cells().map(|v| v.slot()).collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| Cell { inner, slot }))
            .collect()
    }
    fn surfaces(&self) -> Vec<Surface> {
        let slots: Vec<u32> = self.inner.borrow().surfaces().map(|v| v.slot()).collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| Surface { inner, slot }))
            .collect()
    }
    fn materials(&self) -> Vec<Material> {
        let slots: Vec<u32> = self.inner.borrow().materials().map(|v| v.slot()).collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| Material { inner, slot }))
            .collect()
    }
    fn transforms(&self) -> Vec<Transform> {
        let slots: Vec<u32> = self.inner.borrow().transforms().map(|v| v.slot()).collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| Transform { inner, slot }))
            .collect()
    }
    fn data_card(&self, name: &str) -> Option<DataCard> {
        let slot = self.inner.borrow().data_card(name)?.slot();
        Some(self.handle(slot, |inner, slot| DataCard { inner, slot }))
    }
    #[pyo3(signature = (mnemonic=None))]
    fn data_cards(&self, mnemonic: Option<&str>) -> Vec<DataCard> {
        let slots: Vec<u32> = self
            .inner
            .borrow()
            .data_cards()
            .filter(|v| {
                mnemonic.is_none_or(|want| {
                    v.mnemonic()
                        .is_some_and(|m| m.eq_ignore_ascii_case(want.trim()))
                })
            })
            .map(|v| v.slot())
            .collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| DataCard { inner, slot }))
            .collect()
    }
    fn cell_parameter_cards(&self) -> Vec<DataCard> {
        let slots: Vec<u32> = self
            .inner
            .borrow()
            .cell_parameter_cards()
            .map(|v| v.slot())
            .collect();
        slots
            .into_iter()
            .map(|slot| self.handle(slot, |inner, slot| DataCard { inner, slot }))
            .collect()
    }
    fn read_files(&self) -> Vec<String> {
        self.inner
            .borrow()
            .read_files()
            .into_iter()
            .map(|r| r.path)
            .collect()
    }

    // --- structural edits ---------------------------------------------------
    #[pyo3(signature = (text, after=None))]
    fn add_cell(&self, py: Python<'_>, text: &str, after: Option<i64>) -> PyResult<Cell> {
        let cell = add_cell_unchecked(self, text, after)?;
        let names = card_names(&self.inner.borrow().per_cell_cards());
        if !names.is_empty() {
            warn_entries(py, "cell", &names)?;
        }
        Ok(cell)
    }
    #[pyo3(signature = (text, after=None))]
    fn add_surface(&self, py: Python<'_>, text: &str, after: Option<i64>) -> PyResult<Surface> {
        let slot = {
            let mut m = self.inner.borrow_mut();
            match after {
                Some(id) => {
                    let anchor =
                        anchor_slot(&m, id, "surface", |m, id| m.surface(id).map(|v| v.slot()))?;
                    m.insert_card_after(anchor, CardKind::Surface, text)
                }
                None => m.add_surface(text).map(|h| h.slot()),
            }
            .map_err(edit_err)?
        };
        let names = card_names(&self.inner.borrow().per_surface_cards());
        if !names.is_empty() {
            warn_entries(py, "surface", &names)?;
        }
        Ok(Surface {
            inner: self.inner.clone(),
            slot,
        })
    }
    #[pyo3(signature = (text, after=None))]
    fn add_material(&self, text: &str, after: Option<i64>) -> PyResult<Material> {
        let slot = {
            let mut m = self.inner.borrow_mut();
            match after {
                Some(id) => {
                    let anchor =
                        anchor_slot(&m, id, "material", |m, id| m.material(id).map(|v| v.slot()))?;
                    insert_data_card_after(&mut m, anchor, text, "an Mn material card", |m, s| {
                        m.material_at(s).is_some()
                    })?
                }
                None => m.add_material(text).map_err(edit_err)?.slot(),
            }
        };
        Ok(Material {
            inner: self.inner.clone(),
            slot,
        })
    }
    #[pyo3(signature = (text, after=None))]
    fn add_transform(&self, text: &str, after: Option<i64>) -> PyResult<Transform> {
        let slot = {
            let mut m = self.inner.borrow_mut();
            match after {
                Some(id) => {
                    let anchor = anchor_slot(&m, id, "transform", |m, id| {
                        m.transform(id).map(|v| v.slot())
                    })?;
                    insert_data_card_after(&mut m, anchor, text, "a TRn transform card", |m, s| {
                        m.transform_at(s).is_some()
                    })?
                }
                None => m.add_transform(text).map_err(edit_err)?.slot(),
            }
        };
        Ok(Transform {
            inner: self.inner.clone(),
            slot,
        })
    }
    #[pyo3(signature = (text, after=None))]
    fn add_data_card(&self, text: &str, after: Option<&Bound<'_, PyAny>>) -> PyResult<DataCard> {
        let anchor = match after {
            None => None,
            Some(a) => Some(self.data_anchor(a)?),
        };
        let slot = {
            let mut m = self.inner.borrow_mut();
            match anchor {
                Some(anchor) => m.insert_card_after(anchor, CardKind::Data, text),
                None => m.add_data_card(text).map(|h| h.slot()),
            }
            .map_err(edit_err)?
        };
        Ok(DataCard {
            inner: self.inner.clone(),
            slot,
        })
    }

    // --- renumbering --------------------------------------------------------
    /// Snapshot the dict into a Rust table once (ids absent from it map to
    /// themselves): the closure is then `Fn + Sync`, callable from every
    /// worker thread with no GIL involved.
    fn renumber(&self, kind: &str, mapping: &Bound<'_, PyDict>) -> PyResult<Vec<String>> {
        let kind = id_kind(kind)?;
        let mut table = std::collections::HashMap::new();
        for (k, v) in mapping.iter() {
            table.insert(k.extract::<i64>()?, v.extract::<i64>()?);
        }
        let unfollowed = self
            .inner
            .borrow_mut()
            .renumber(kind, move |i| *table.get(&i).unwrap_or(&i));
        Ok(unfollowed.iter().map(ToString::to_string).collect())
    }

    fn offset(&self, kind: &str, delta: i64) -> PyResult<Vec<String>> {
        let kind = id_kind(kind)?;
        let unfollowed = self.inner.borrow_mut().renumber(kind, move |i| i + delta);
        Ok(unfollowed.iter().map(ToString::to_string).collect())
    }

    // --- analysis / composition ---------------------------------------------
    fn validate(&self) -> Vec<Problem> {
        self.inner.borrow().validate().iter().map(problem).collect()
    }
    fn universe_ids(&self) -> Vec<i64> {
        self.inner.borrow().universe_ids()
    }
    fn universe_graph(&self, py: Python<'_>) -> PyResult<UniverseGraph> {
        let inner = self.inner.borrow().universe_graph();
        if !inner.data_cards().is_empty() {
            let message = format!(
                "the universe graph reads cell cards only; {} may set U, FILL, TRCL or LAT \
                 too, so it may be incomplete",
                inner.data_cards().join(", ")
            );
            let message = std::ffi::CString::new(message).expect("no NUL in card names");
            PyErr::warn(
                py,
                &py.get_type::<pyo3::exceptions::PyUserWarning>(),
                &message,
                1,
            )?;
        }
        Ok(UniverseGraph { inner })
    }
    fn extract_universe(&self, u: i64) -> Model {
        Model::wrap(self.inner.borrow().extract_universe(u))
    }
    fn extract_cells(&self, ids: Vec<i64>) -> Model {
        Model::wrap(self.inner.borrow().extract_cells(&ids))
    }
    fn clear_data_cards(&self) {
        self.inner.borrow_mut().clear_data_cards();
    }
    fn merge(&self, others: Vec<Bound<'_, Model>>) -> PyResult<()> {
        // Deref the `Ref` to the `Model` before cloning, so this is unambiguously
        // `Model::clone` (a bare `.clone()` on a `Ref` reads as `Ref::clone`).
        let owned: Vec<migjorn_core::Model> = others
            .iter()
            .map(|b| (*b.borrow().inner.borrow()).clone())
            .collect();
        self.inner.borrow_mut().merge(owned).map_err(|errs| {
            let msg = errs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ");
            MergeError::new_err(msg)
        })
    }

    fn __repr__(&self) -> String {
        let m = self.inner.borrow();
        let title = match m.title() {
            Some(t) => format!("{t:?}"),
            None => "None".to_owned(),
        };
        format!(
            "Model(title={title}, {} cells, {} surfaces, {} materials, {} transforms)",
            m.cells().count(),
            m.surfaces().count(),
            m.materials().count(),
            m.transforms().count()
        )
    }

    fn __str__(&self) -> String {
        self.inner.borrow().to_source()
    }
}

// ===========================================================================
// Cell
// ===========================================================================

/// A live handle onto a cell card. Reads reflect current model state; a handle to
/// a removed cell raises `ValueError` on use.
#[pyclass(unsendable, module = "migjorn")]
struct Cell {
    inner: Shared,
    slot: u32,
}

handle_impl!(
    Cell,
    cell_at,
    cell_mut_at,
    migjorn_core::Cell<'_>,
    migjorn_core::CellMut<'_>
);

#[pymethods]
impl Cell {
    #[getter]
    fn id(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.id())
    }
    #[setter(id)]
    fn assign_id(&self, _value: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(id_assignment("cell"))
    }
    /// Rewrite this card's own id only; references elsewhere do not move.
    #[pyo3(name = "set_id")]
    fn set_own_id(&self, id: i64) -> PyResult<()> {
        self.edit(|h| h.set_id(id))
    }
    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        self.same_card(other)
    }
    fn __hash__(&self) -> u64 {
        self.card_hash()
    }
    #[getter]
    fn material(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.material())
    }
    #[setter]
    fn set_material(&self, value: i64) -> PyResult<()> {
        self.edit(|h| h.set_material(value))
    }
    #[getter]
    fn density(&self) -> PyResult<Option<f64>> {
        self.read(|v| v.density())
    }
    #[setter]
    fn set_density(&self, value: f64) -> PyResult<()> {
        self.edit(|h| h.set_density(value))
    }
    #[getter]
    fn is_void(&self) -> PyResult<bool> {
        self.read(|v| v.is_void())
    }
    #[getter]
    fn like(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.like())
    }
    #[getter]
    fn universe(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.universe())?.map_err(read_err)
    }
    #[setter]
    fn set_universe(&self, value: Option<i64>) -> PyResult<()> {
        self.edit(|h| h.set_universe(value))
    }
    #[getter]
    fn lattice(&self) -> PyResult<Option<u8>> {
        self.read(|v| v.lattice())?.map_err(read_err)
    }
    #[setter]
    fn set_lattice(&self, value: Option<u8>) -> PyResult<()> {
        self.edit(|h| h.set_lattice(value))
    }
    #[getter]
    fn material_override(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.material_override())?.map_err(read_err)
    }
    #[getter]
    fn density_override(&self) -> PyResult<Option<f64>> {
        self.read(|v| v.density_override())?.map_err(read_err)
    }
    fn importance(&self, particle: &str) -> PyResult<Option<f64>> {
        self.read(|v| v.importance(particle))?.map_err(read_err)
    }
    #[pyo3(signature = (particle, value))]
    fn set_importance(&self, particle: &str, value: Option<f64>) -> PyResult<()> {
        self.edit(|h| h.set_importance(particle, value))
    }
    #[getter]
    fn fill(&self) -> PyResult<Option<Fill>> {
        let fill = self.read(|v| v.fill())?.map_err(read_err)?;
        Ok(fill.map(|inner| Fill { inner }))
    }
    #[setter]
    fn set_fill(&self, value: Option<PyRef<'_, Fill>>) -> PyResult<()> {
        let fill = value.map(|f| f.inner.clone());
        self.edit(|h| h.set_fill(fill.as_ref()))
    }
    #[getter]
    fn trcl(&self) -> PyResult<Option<TransformSpec>> {
        let trcl = self.read(|v| v.trcl())?.map_err(read_err)?;
        Ok(trcl.map(|inner| TransformSpec { inner }))
    }
    #[setter]
    fn set_trcl(&self, value: Option<PyRef<'_, TransformSpec>>) -> PyResult<()> {
        let spec = value.map(|t| t.inner.clone());
        self.edit(|h| h.set_trcl(spec.as_ref()))
    }
    #[getter]
    fn signed_surfaces(&self) -> PyResult<Vec<i64>> {
        self.read(|v| v.signed_surfaces())
    }
    #[getter]
    fn surface_ids(&self) -> PyResult<Vec<i64>> {
        self.read(|v| v.surface_ids())
    }
    #[getter]
    fn cell_refs(&self) -> PyResult<Vec<i64>> {
        self.read(|v| v.cell_refs())
    }
    #[getter]
    fn params(&self) -> PyResult<Vec<CellParam>> {
        self.read(|v| v.params().into_iter().map(cell_param).collect())
    }
    fn param(&self, key: &str) -> PyResult<Option<CellParam>> {
        self.read(|v| v.param(key).map(cell_param))
    }
    fn set_param(&self, key: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = value_text(value)?;
        self.edit(|h| h.set_param(key, &value))
    }
    fn add_param(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.add_param(text))
    }
    fn remove_param(&self, key: &str) -> PyResult<bool> {
        self.edit(|h| h.remove_param(key))
    }
    #[getter]
    fn geometry(&self) -> PyResult<Vec<GeometryTerm>> {
        self.read(|v| v.geometry().into_iter().map(geometry_term).collect())
    }
    #[getter]
    fn geometry_expr(&self) -> PyResult<Expr> {
        let inner = self.read(|v| v.geometry_expr())?.map_err(read_err)?;
        Ok(Expr { inner })
    }
    #[getter]
    fn geometry_text(&self) -> PyResult<String> {
        self.read(|v| v.geometry_text())
    }
    #[setter]
    fn set_geometry_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_geometry(value))
    }
    /// `position` accepts a negative index the way `list[-1]` does — resolved
    /// against the current term count before the edit. `insert_geometry_term`
    /// deliberately does not: "insert before" vs. "insert after" the resolved
    /// term is ambiguous for a negative index in a way replacement is not.
    fn set_geometry_term(&self, position: isize, text: &str) -> PyResult<()> {
        let len = self.read(|v| v.geometry().len())?;
        let position = resolve_index(position, len)?;
        self.edit(|h| h.set_geometry_term(position, text))
    }
    fn insert_geometry_term(&self, position: usize, text: &str) -> PyResult<()> {
        self.edit(|h| h.insert_geometry_term(position, text))
    }
    fn append_comment(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.append_comment(text))
    }
    #[getter]
    fn well_formed(&self) -> PyResult<bool> {
        self.read(|v| v.well_formed())
    }
    #[getter]
    fn diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
        self.card_diagnostics()
    }
    #[getter]
    fn line(&self) -> PyResult<usize> {
        self.read(|v| v.line())
    }
    #[getter]
    fn comments(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.comments().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn header(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.header().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn text(&self) -> PyResult<String> {
        self.source_text()
    }
    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_text(value))
    }
    fn remove(&self) -> bool {
        self.remove_card()
    }

    fn __repr__(&self) -> String {
        match self.inner.borrow().cell_at(self.slot) {
            Some(v) => format!("Cell(id={})", py_opt_i64(v.id())),
            None => "Cell(<removed>)".to_owned(),
        }
    }
    fn __str__(&self) -> PyResult<String> {
        self.source_text()
    }
}

fn cell_param(p: migjorn_core::CellParam) -> CellParam {
    CellParam {
        key: p.key,
        particle: p.particle,
        starred: p.starred,
        value: p.value,
    }
}

/// Resolve a Python-style index (negative counts from the end, `list[-1]`
/// fashion) against a length, raising the same error `set_geometry_term`
/// itself would for a position past the end.
fn resolve_index(position: isize, len: usize) -> PyResult<usize> {
    let resolved = if position < 0 {
        position + len as isize
    } else {
        position
    };
    usize::try_from(resolved).map_err(|_| edit_err(EditError::NoSuchField))
}

fn geometry_term(t: migjorn_core::GeometryTerm) -> GeometryTerm {
    let kind = match t.kind {
        migjorn_core::GeometryTermKind::Surface => "surface",
        migjorn_core::GeometryTermKind::Complement => "complement",
        migjorn_core::GeometryTermKind::LParen => "lparen",
        migjorn_core::GeometryTermKind::RParen => "rparen",
        migjorn_core::GeometryTermKind::Union => "union",
    };
    GeometryTerm {
        kind: kind.to_owned(),
        text: t.text,
    }
}

// ===========================================================================
// Surface
// ===========================================================================

/// A live handle onto a surface card.
#[pyclass(unsendable, module = "migjorn")]
struct Surface {
    inner: Shared,
    slot: u32,
}

handle_impl!(
    Surface,
    surface_at,
    surface_mut_at,
    migjorn_core::Surface<'_>,
    migjorn_core::SurfaceMut<'_>
);

#[pymethods]
impl Surface {
    #[getter]
    fn id(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.id())
    }
    #[setter(id)]
    fn assign_id(&self, _value: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(id_assignment("surface"))
    }
    /// Rewrite this card's own id only; references elsewhere do not move.
    #[pyo3(name = "set_id")]
    fn set_own_id(&self, id: i64) -> PyResult<()> {
        self.edit(|h| h.set_id(id))
    }
    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        self.same_card(other)
    }
    fn __hash__(&self) -> u64 {
        self.card_hash()
    }
    #[getter]
    fn mnemonic(&self) -> PyResult<Option<String>> {
        self.read(|v| v.mnemonic().map(str::to_owned))
    }
    #[getter]
    fn coeffs(&self) -> PyResult<Vec<f64>> {
        self.read(|v| v.coeffs())?.map_err(read_err)
    }
    #[setter]
    fn set_coeffs(&self, values: Vec<f64>) -> PyResult<()> {
        self.edit(|h| h.set_coeffs(&values))
    }
    fn set_coeff(&self, index: usize, value: f64) -> PyResult<()> {
        self.edit(|h| h.set_coeff(index, value))
    }
    #[getter]
    fn transform(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.transform())
    }
    #[setter]
    fn set_transform(&self, value: Option<i64>) -> PyResult<()> {
        self.edit(|h| h.set_transform(value))
    }
    #[getter]
    fn reflective(&self) -> PyResult<bool> {
        self.read(|v| v.reflective())
    }
    #[setter]
    fn set_reflective(&self, value: bool) -> PyResult<()> {
        self.edit(|h| h.set_reflective(value))
    }
    #[getter]
    fn white(&self) -> PyResult<bool> {
        self.read(|v| v.white())
    }
    #[setter]
    fn set_white(&self, value: bool) -> PyResult<()> {
        self.edit(|h| h.set_white(value))
    }
    fn append_comment(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.append_comment(text))
    }
    #[getter]
    fn well_formed(&self) -> PyResult<bool> {
        self.read(|v| v.well_formed())
    }
    #[getter]
    fn diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
        self.card_diagnostics()
    }
    #[getter]
    fn line(&self) -> PyResult<usize> {
        self.read(|v| v.line())
    }
    #[getter]
    fn comments(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.comments().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn header(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.header().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn text(&self) -> PyResult<String> {
        self.source_text()
    }
    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_text(value))
    }
    fn remove(&self) -> bool {
        self.remove_card()
    }

    fn __repr__(&self) -> String {
        match self.inner.borrow().surface_at(self.slot) {
            Some(v) => format!("Surface(id={})", py_opt_i64(v.id())),
            None => "Surface(<removed>)".to_owned(),
        }
    }
    fn __str__(&self) -> PyResult<String> {
        self.source_text()
    }
}

// ===========================================================================
// Material
// ===========================================================================

/// A live handle onto an `Mn` material card.
#[pyclass(unsendable, module = "migjorn")]
struct Material {
    inner: Shared,
    slot: u32,
}

handle_impl!(
    Material,
    material_at,
    material_mut_at,
    migjorn_core::Material<'_>,
    migjorn_core::MaterialMut<'_>
);

impl Material {
    /// An entry given as its index (negative counts from the end) or its
    /// ZAID, as `Material.entry_index` finds it.
    fn entry(&self, entry: &Bound<'_, PyAny>) -> PyResult<usize> {
        if entry.is_instance_of::<PyString>() {
            let zaid: String = entry.extract()?;
            return self
                .read(|v| v.entry_index(&zaid))?
                .ok_or_else(|| PyValueError::new_err(format!("no entry with ZAID {zaid}")));
        }
        let index: isize = entry
            .extract()
            .map_err(|_| PyTypeError::new_err("an entry is its index (int) or its ZAID (str)"))?;
        let len = self.read(|v| v.entries().len())?;
        let resolved = if index < 0 {
            index + len as isize
        } else {
            index
        };
        usize::try_from(resolved)
            .ok()
            .filter(|&i| i < len)
            .ok_or_else(|| {
                PyValueError::new_err(format!("entry {index} is out of range ({len} entries)"))
            })
    }
}

#[pymethods]
impl Material {
    #[getter]
    fn id(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.id())
    }
    #[setter(id)]
    fn assign_id(&self, _value: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(id_assignment("material"))
    }
    /// Rewrite this card's own id only; references elsewhere do not move.
    #[pyo3(name = "set_id")]
    fn set_own_id(&self, id: i64) -> PyResult<()> {
        self.edit(|h| h.set_id(id))
    }
    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        self.same_card(other)
    }
    fn __hash__(&self) -> u64 {
        self.card_hash()
    }
    #[getter]
    fn entries(&self) -> PyResult<Vec<(String, f64)>> {
        self.read(|v| {
            v.entries()
                .into_iter()
                .map(|(z, f)| (z.to_owned(), f))
                .collect()
        })
    }
    /// Keyword name (lowercased) to its value text.
    #[getter]
    fn keywords(&self) -> PyResult<std::collections::BTreeMap<String, String>> {
        let entries = self.read(|v| {
            v.keywords().map(|k| {
                k.iter()
                    .map(|e| (e.name.to_ascii_lowercase(), e.values.text().to_owned()))
                    .collect()
            })
        })?;
        entries.map_err(read_err)
    }
    fn entry_index(&self, zaid: &str) -> PyResult<Option<usize>> {
        self.read(|v| v.entry_index(zaid))
    }
    fn set_fraction(&self, entry: &Bound<'_, PyAny>, value: f64) -> PyResult<()> {
        let entry = self.entry(entry)?;
        self.edit(|h| h.set_fraction(entry, value))
    }
    fn set_zaid(&self, entry: &Bound<'_, PyAny>, zaid: &str) -> PyResult<()> {
        let entry = self.entry(entry)?;
        self.edit(|h| h.set_zaid(entry, zaid))
    }
    fn add_entry(&self, zaid: &str, fraction: f64) -> PyResult<()> {
        self.edit(|h| h.add_entry(zaid, fraction))
    }
    fn remove_entry(&self, entry: &Bound<'_, PyAny>) -> PyResult<()> {
        let entry = self.entry(entry)?;
        self.edit(|h| h.remove_entry(entry))
    }
    fn set_keyword(&self, name: &str, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let value = value_text(value)?;
        self.edit(|h| h.set_keyword(name, &value))
    }
    fn remove_keyword(&self, name: &str) -> PyResult<bool> {
        self.edit(|h| h.remove_keyword(name))
    }
    fn append_comment(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.append_comment(text))
    }
    #[getter]
    fn well_formed(&self) -> PyResult<bool> {
        self.read(|v| v.well_formed())
    }
    #[getter]
    fn diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
        self.card_diagnostics()
    }
    #[getter]
    fn line(&self) -> PyResult<usize> {
        self.read(|v| v.line())
    }
    #[getter]
    fn comments(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.comments().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn header(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.header().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn text(&self) -> PyResult<String> {
        self.source_text()
    }
    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_text(value))
    }
    fn remove(&self) -> bool {
        self.remove_card()
    }

    fn __repr__(&self) -> String {
        match self.inner.borrow().material_at(self.slot) {
            Some(v) => format!("Material(id={})", py_opt_i64(v.id())),
            None => "Material(<removed>)".to_owned(),
        }
    }
    fn __str__(&self) -> PyResult<String> {
        self.source_text()
    }
}

// ===========================================================================
// Transform
// ===========================================================================

/// A live handle onto a `TRn` / `*TRn` transform card.
#[pyclass(unsendable, module = "migjorn")]
struct Transform {
    inner: Shared,
    slot: u32,
}

handle_impl!(
    Transform,
    transform_at,
    transform_mut_at,
    migjorn_core::Transform<'_>,
    migjorn_core::TransformMut<'_>
);

#[pymethods]
impl Transform {
    #[getter]
    fn id(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.id())
    }
    #[setter(id)]
    fn assign_id(&self, _value: &Bound<'_, PyAny>) -> PyResult<()> {
        Err(id_assignment("transform"))
    }
    /// Rewrite this card's own id only; references elsewhere do not move.
    #[pyo3(name = "set_id")]
    fn set_own_id(&self, id: i64) -> PyResult<()> {
        self.edit(|h| h.set_id(id))
    }
    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        self.same_card(other)
    }
    fn __hash__(&self) -> u64 {
        self.card_hash()
    }
    #[getter]
    fn degrees(&self) -> PyResult<bool> {
        self.read(|v| v.degrees())
    }
    #[getter]
    fn values(&self) -> PyResult<Vec<Option<f64>>> {
        self.read(|v| v.values().expand())?.map_err(read_err)
    }
    #[setter]
    fn set_values(&self, values: Vec<f64>) -> PyResult<()> {
        self.edit(|h| h.set_values(&values))
    }
    #[getter]
    fn affine(&self) -> PyResult<Affine> {
        let inner = self.read(|v| v.affine())?.map_err(read_err)?;
        Ok(Affine { inner })
    }
    fn append_comment(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.append_comment(text))
    }
    #[getter]
    fn well_formed(&self) -> PyResult<bool> {
        self.read(|v| v.well_formed())
    }
    #[getter]
    fn diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
        self.card_diagnostics()
    }
    #[getter]
    fn line(&self) -> PyResult<usize> {
        self.read(|v| v.line())
    }
    #[getter]
    fn comments(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.comments().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn header(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.header().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn text(&self) -> PyResult<String> {
        self.source_text()
    }
    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_text(value))
    }
    fn remove(&self) -> bool {
        self.remove_card()
    }

    fn __repr__(&self) -> String {
        match self.inner.borrow().transform_at(self.slot) {
            Some(v) => format!("Transform(id={})", py_opt_i64(v.id())),
            None => "Transform(<removed>)".to_owned(),
        }
    }
    fn __str__(&self) -> PyResult<String> {
        self.source_text()
    }
}

// ===========================================================================
// DataCard
// ===========================================================================

/// A live handle onto any data card, `Mn` and `TRn` included.
#[pyclass(unsendable, module = "migjorn")]
struct DataCard {
    inner: Shared,
    slot: u32,
}

handle_impl!(
    DataCard,
    data_card_at,
    data_card_mut_at,
    migjorn_core::DataCard<'_>,
    migjorn_core::DataCardMut<'_>
);

#[pymethods]
impl DataCard {
    #[getter]
    fn name(&self) -> PyResult<Option<String>> {
        self.read(|v| v.name().map(str::to_owned))
    }
    #[getter]
    fn mnemonic(&self) -> PyResult<Option<String>> {
        self.read(|v| v.mnemonic().map(str::to_ascii_lowercase))
    }
    #[getter]
    fn number(&self) -> PyResult<Option<i64>> {
        self.read(|v| v.number())
    }
    #[getter]
    fn particle(&self) -> PyResult<Option<String>> {
        self.read(|v| v.particle().map(str::to_owned))
    }
    #[getter]
    fn starred(&self) -> PyResult<bool> {
        self.read(|v| v.starred())
    }
    #[getter]
    fn words(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.values().words().map(str::to_owned).collect())
    }
    #[setter]
    fn set_words(&self, words: Vec<Bound<'_, PyAny>>) -> PyResult<()> {
        let words = words.iter().map(value_text).collect::<PyResult<Vec<_>>>()?;
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        self.edit(|h| h.set_words(&words))
    }
    #[getter]
    fn values(&self) -> PyResult<Vec<Option<f64>>> {
        self.read(|v| v.values().expand())?.map_err(read_err)
    }
    fn set_keyword(
        &self,
        name: &str,
        value: &Bound<'_, PyAny>,
        keywords: Vec<String>,
    ) -> PyResult<()> {
        let value = value_text(value)?;
        let keys: Vec<&str> = keywords.iter().map(String::as_str).collect();
        self.edit(|h| h.set_keyword(name, &value, &keys))
    }
    fn remove_keyword(&self, name: &str, keywords: Vec<String>) -> PyResult<bool> {
        let keys: Vec<&str> = keywords.iter().map(String::as_str).collect();
        self.edit(|h| h.remove_keyword(name, &keys))
    }
    fn keyword_entries(&self, keywords: Vec<String>) -> PyResult<Vec<KeywordEntry>> {
        let names: Vec<&str> = keywords.iter().map(String::as_str).collect();
        let entries = self.read(|v| {
            v.keyword_entries(&names).map(|entries| {
                entries
                    .iter()
                    .map(|e| KeywordEntry {
                        keyword: keywords[e.keyword].clone(),
                        name: e.name.to_owned(),
                        words: e.values.words().map(str::to_owned).collect(),
                        text: e.values.text().to_owned(),
                        values: e.values.expand().map_err(|e| e.message),
                    })
                    .collect()
            })
        })?;
        entries.map_err(read_err)
    }
    fn tally_bins(&self) -> PyResult<Vec<TallyBin>> {
        let bins = self.read(|v| v.tally_bins())?.map_err(read_err)?;
        Ok(bins.into_iter().map(|inner| TallyBin { inner }).collect())
    }
    fn append_comment(&self, text: &str) -> PyResult<()> {
        self.edit(|h| h.append_comment(text))
    }
    #[getter]
    fn diagnostics(&self) -> PyResult<Vec<Diagnostic>> {
        self.card_diagnostics()
    }
    #[getter]
    fn line(&self) -> PyResult<usize> {
        self.read(|v| v.line())
    }
    #[getter]
    fn comments(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.comments().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn header(&self) -> PyResult<Vec<String>> {
        self.read(|v| v.header().into_iter().map(str::to_owned).collect())
    }
    #[getter]
    fn text(&self) -> PyResult<String> {
        self.source_text()
    }
    #[setter]
    fn set_text(&self, value: &str) -> PyResult<()> {
        self.edit(|h| h.set_text(value))
    }
    fn remove(&self) -> bool {
        self.remove_card()
    }

    fn __repr__(&self) -> String {
        match self.inner.borrow().data_card_at(self.slot) {
            Some(v) => match v.name() {
                Some(name) => format!("DataCard(name={name:?})"),
                None => "DataCard(name=None)".to_owned(),
            },
            None => "DataCard(<removed>)".to_owned(),
        }
    }
    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        self.same_card(other)
    }
    fn __hash__(&self) -> u64 {
        self.card_hash()
    }
    fn __str__(&self) -> PyResult<String> {
        self.source_text()
    }
}

// ===========================================================================
// Value objects
// ===========================================================================

/// A transform written on a cell: a `TRn` number, or inline values.
#[pyclass(unsendable, eq, module = "migjorn")]
#[derive(Clone, PartialEq)]
struct TransformSpec {
    inner: migjorn_core::TransformSpec,
}

#[pymethods]
impl TransformSpec {
    /// A reference to the `TRn` card `number`.
    #[new]
    fn new(number: i64) -> Self {
        TransformSpec {
            inner: migjorn_core::TransformSpec::Number(number),
        }
    }
    /// Inline values, `o1 o2 o3 xx' yx' …` as on a `TR` card; `degrees` for
    /// rotation entries given as angles (`*TRCL`, `*FILL`).
    #[staticmethod]
    #[pyo3(signature = (values, degrees=false))]
    fn inline(values: Vec<f64>, degrees: bool) -> Self {
        TransformSpec {
            inner: migjorn_core::TransformSpec::Inline { values, degrees },
        }
    }
    #[getter]
    fn number(&self) -> Option<i64> {
        match &self.inner {
            migjorn_core::TransformSpec::Number(n) => Some(*n),
            _ => None,
        }
    }
    #[getter]
    fn values(&self) -> Option<Vec<f64>> {
        match &self.inner {
            migjorn_core::TransformSpec::Inline { values, .. } => Some(values.clone()),
            _ => None,
        }
    }
    #[getter]
    fn degrees(&self) -> bool {
        matches!(
            self.inner,
            migjorn_core::TransformSpec::Inline { degrees: true, .. }
        )
    }
    /// The transform this names, as MCNP builds it; a `TRn` number is looked
    /// up in `model`.
    fn affine(&self, model: &Model) -> PyResult<Affine> {
        let inner = self.inner.affine(&model.inner.borrow()).map_err(read_err)?;
        Ok(Affine { inner })
    }
    fn __repr__(&self) -> String {
        match &self.inner {
            migjorn_core::TransformSpec::Number(n) => format!("TransformSpec({n})"),
            migjorn_core::TransformSpec::Inline { values, degrees } => {
                format!(
                    "TransformSpec.inline({values:?}, degrees={})",
                    py_bool(*degrees)
                )
            }
        }
    }
}

fn py_bool(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn spec(t: &Option<migjorn_core::TransformSpec>) -> Option<TransformSpec> {
    t.clone().map(|inner| TransformSpec { inner })
}

/// A fill array's inclusive index ranges, i then j then k.
type Ranges = ((i32, i32), (i32, i32), (i32, i32));

/// A cell's `FILL` value: one universe, or a lattice array.
#[pyclass(unsendable, eq, module = "migjorn")]
#[derive(Clone, PartialEq)]
struct Fill {
    inner: migjorn_core::Fill,
}

#[pymethods]
impl Fill {
    /// `FILL=universe`, with an optional transform.
    #[new]
    #[pyo3(signature = (universe, transform=None))]
    fn new(universe: i64, transform: Option<PyRef<'_, TransformSpec>>) -> Self {
        Fill {
            inner: migjorn_core::Fill::Single {
                universe,
                transform: transform.map(|t| t.inner.clone()),
            },
        }
    }
    /// A lattice array: three inclusive `(lo, hi)` index ranges and one
    /// `(universe, transform or None)` per element, i fastest.
    #[staticmethod]
    fn array(
        ranges: [(i32, i32); 3],
        entries: Vec<(i64, Option<PyRef<'_, TransformSpec>>)>,
    ) -> Self {
        Fill {
            inner: migjorn_core::Fill::Array {
                ranges,
                entries: entries
                    .into_iter()
                    .map(|(universe, t)| migjorn_core::FillEntry {
                        universe,
                        transform: t.map(|t| t.inner.clone()),
                    })
                    .collect(),
            },
        }
    }
    #[getter]
    fn is_array(&self) -> bool {
        matches!(self.inner, migjorn_core::Fill::Array { .. })
    }
    /// The filled universe; `None` for an array.
    #[getter]
    fn universe(&self) -> Option<i64> {
        match &self.inner {
            migjorn_core::Fill::Single { universe, .. } => Some(*universe),
            _ => None,
        }
    }
    /// The single fill's transform; `None` for an array or no transform.
    #[getter]
    fn transform(&self) -> Option<TransformSpec> {
        match &self.inner {
            migjorn_core::Fill::Single { transform, .. } => spec(transform),
            _ => None,
        }
    }
    #[getter]
    fn ranges(&self) -> Option<Ranges> {
        match &self.inner {
            migjorn_core::Fill::Array { ranges, .. } => Some((ranges[0], ranges[1], ranges[2])),
            _ => None,
        }
    }
    #[getter]
    fn entries(&self) -> Option<Vec<(i64, Option<TransformSpec>)>> {
        match &self.inner {
            migjorn_core::Fill::Array { entries, .. } => Some(
                entries
                    .iter()
                    .map(|e| (e.universe, spec(&e.transform)))
                    .collect(),
            ),
            _ => None,
        }
    }
    /// Every universe named, in order, sign as written.
    #[getter]
    fn universes(&self) -> Vec<i64> {
        self.inner.universes()
    }
    fn __repr__(&self) -> String {
        match &self.inner {
            migjorn_core::Fill::Single {
                universe,
                transform,
            } => match spec(transform) {
                Some(t) => format!("Fill({universe}, {})", t.__repr__()),
                None => format!("Fill({universe})"),
            },
            migjorn_core::Fill::Array { ranges, entries } => {
                format!("Fill.array({ranges:?}, <{} entries>)", entries.len())
            }
        }
    }
}

type Vec3 = (f64, f64, f64);

fn t3(a: [f64; 3]) -> Vec3 {
    (a[0], a[1], a[2])
}

/// The map from an auxiliary frame to the main one:
/// `main = rotation · aux + translation`. Column `k` of `rotation` is
/// auxiliary axis `k` in main coordinates.
#[pyclass(unsendable, eq, module = "migjorn")]
#[derive(Clone, PartialEq)]
struct Affine {
    inner: migjorn_core::Affine,
}

#[pymethods]
impl Affine {
    #[staticmethod]
    fn identity() -> Self {
        Affine {
            inner: migjorn_core::Affine::IDENTITY,
        }
    }
    /// The transform MCNP builds from the values of a `TR` card.
    #[staticmethod]
    #[pyo3(signature = (values, degrees=false))]
    fn from_mcnp(values: Vec<f64>, degrees: bool) -> PyResult<Self> {
        let inner =
            migjorn_core::Affine::from_mcnp(&values, degrees).map_err(ReadError::new_err)?;
        Ok(Affine { inner })
    }
    #[getter]
    fn rotation(&self) -> (Vec3, Vec3, Vec3) {
        let r = self.inner.rotation;
        (t3(r[0]), t3(r[1]), t3(r[2]))
    }
    #[getter]
    fn translation(&self) -> Vec3 {
        t3(self.inner.translation)
    }
    #[getter]
    fn is_reflection(&self) -> bool {
        self.inner.is_reflection()
    }
    fn apply(&self, point: [f64; 3]) -> Vec3 {
        t3(self.inner.apply(point))
    }
    fn apply_inverse(&self, point: [f64; 3]) -> Vec3 {
        t3(self.inner.apply_inverse(point))
    }
    fn rotate(&self, vector: [f64; 3]) -> Vec3 {
        t3(self.inner.rotate(vector))
    }
    fn then(&self, outer: &Affine) -> Affine {
        Affine {
            inner: self.inner.then(&outer.inner),
        }
    }
    fn inverse(&self) -> Affine {
        Affine {
            inner: self.inner.inverse(),
        }
    }
    fn __repr__(&self) -> String {
        self.inner.to_string()
    }
}

/// One `keyword [=] values` entry of a data card.
#[pyclass(unsendable, module = "migjorn")]
struct KeywordEntry {
    /// The keyword as given to `keyword_entries`.
    #[pyo3(get)]
    keyword: String,
    /// The keyword as written on the card.
    #[pyo3(get)]
    name: String,
    #[pyo3(get)]
    words: Vec<String>,
    #[pyo3(get)]
    text: String,
    values: Result<Vec<Option<f64>>, String>,
}

#[pymethods]
impl KeywordEntry {
    /// The values with shortcuts expanded; `None` for a jumped (`J`) value.
    #[getter]
    fn values(&self) -> PyResult<Vec<Option<f64>>> {
        self.values.clone().map_err(ReadError::new_err)
    }
    /// The values as numbers, shortcuts expanded; a `J` is an error.
    #[getter]
    fn numbers(&self) -> PyResult<Vec<f64>> {
        let values = self.values()?;
        values
            .into_iter()
            .map(|v| v.ok_or_else(|| ReadError::new_err("a value is left at its default (`J`)")))
            .collect()
    }
    fn __repr__(&self) -> String {
        format!("KeywordEntry({:?}, {:?})", self.keyword, self.text)
    }
}

/// The universe structure of a model; see `Model.universe_graph`.
#[pyclass(frozen, module = "migjorn")]
struct UniverseGraph {
    inner: migjorn_core::UniverseGraph,
}

#[pymethods]
impl UniverseGraph {
    fn universes(&self) -> Vec<i64> {
        self.inner.universes()
    }
    fn cells(&self, u: i64) -> Vec<i64> {
        self.inner.cells(u).to_vec()
    }
    fn placements(&self, u: i64) -> Vec<Placement> {
        self.inner
            .placements(u)
            .iter()
            .map(|p| Placement { inner: p.clone() })
            .collect()
    }
    fn reachable(&self) -> Vec<i64> {
        self.inner.reachable()
    }
    fn unreachable(&self) -> Vec<i64> {
        self.inner.unreachable()
    }
    #[getter]
    fn unread(&self) -> Vec<(i64, String)> {
        self.inner
            .unread()
            .iter()
            .map(|(id, e)| (*id, e.message.clone()))
            .collect()
    }
    #[getter]
    fn data_cards(&self) -> Vec<String> {
        self.inner.data_cards().to_vec()
    }
    fn __repr__(&self) -> String {
        format!("UniverseGraph(universes={:?})", self.inner.universes())
    }
}

/// One cell filling a universe.
#[pyclass(frozen, module = "migjorn")]
struct Placement {
    inner: migjorn_core::Placement,
}

#[pymethods]
impl Placement {
    #[getter]
    fn cell(&self) -> i64 {
        self.inner.cell
    }
    #[getter]
    fn parent(&self) -> i64 {
        self.inner.parent
    }
    #[getter]
    fn lattice(&self) -> bool {
        self.inner.lattice
    }
    #[getter]
    fn transform(&self) -> Option<TransformSpec> {
        spec(&self.inner.transform)
    }
    #[getter]
    fn trcl(&self) -> Option<TransformSpec> {
        spec(&self.inner.trcl)
    }
    fn __repr__(&self) -> String {
        format!(
            "Placement(cell={}, parent={}, lattice={})",
            self.inner.cell,
            self.inner.parent,
            py_bool(self.inner.lattice)
        )
    }
}

/// A cell or surface in a tally bin.
#[pyclass(frozen, eq, hash, module = "migjorn")]
#[derive(Clone, PartialEq, Eq, Hash)]
struct BinRef {
    inner: migjorn_core::BinRef,
}

#[pymethods]
impl BinRef {
    #[getter]
    fn number(&self) -> i64 {
        self.inner.number
    }
    #[getter]
    fn facet(&self) -> Option<u8> {
        self.inner.facet
    }
    #[getter]
    fn element(&self) -> Option<(i64, i64, i64)> {
        self.inner.element.map(|[i, j, k]| (i, j, k))
    }
    fn __repr__(&self) -> String {
        format!("BinRef({:?})", self.inner.to_string())
    }
    fn __str__(&self) -> String {
        self.inner.to_string()
    }
}

/// One bin of a tally card, as MCNP makes it.
#[pyclass(frozen, eq, hash, module = "migjorn")]
#[derive(Clone, PartialEq, Eq, Hash)]
struct TallyBin {
    inner: migjorn_core::TallyBin,
}

#[pymethods]
impl TallyBin {
    #[getter]
    fn is_total(&self) -> bool {
        self.inner == migjorn_core::TallyBin::Total
    }
    #[getter]
    fn levels(&self) -> Vec<Vec<BinRef>> {
        match &self.inner {
            migjorn_core::TallyBin::Levels(levels) => levels
                .iter()
                .map(|l| l.iter().map(|&inner| BinRef { inner }).collect())
                .collect(),
            migjorn_core::TallyBin::Total => Vec::new(),
        }
    }
    #[getter]
    fn first(&self) -> Option<BinRef> {
        self.inner.first().map(|inner| BinRef { inner })
    }
    fn __repr__(&self) -> String {
        format!("TallyBin({:?})", self.inner.to_string())
    }
    fn __str__(&self) -> String {
        self.inner.to_string()
    }
}

/// One `keyword[:particle][=]value` entry on a cell card.
#[pyclass(unsendable, module = "migjorn")]
struct CellParam {
    #[pyo3(get)]
    key: String,
    #[pyo3(get)]
    particle: Option<String>,
    #[pyo3(get)]
    starred: bool,
    #[pyo3(get)]
    value: String,
}

#[pymethods]
impl CellParam {
    fn __repr__(&self) -> String {
        format!("CellParam({:?}, {:?})", self.key, self.value)
    }
}

/// One term of a cell's geometry expression, in file order.
#[pyclass(unsendable, module = "migjorn")]
struct GeometryTerm {
    #[pyo3(get)]
    kind: String,
    #[pyo3(get)]
    text: String,
}

#[pymethods]
impl GeometryTerm {
    fn __repr__(&self) -> String {
        format!("GeometryTerm(kind={:?}, text={:?})", self.kind, self.text)
    }
    /// A term's natural string form is exactly the fragment it is in the
    /// source, so `" ".join(str(t) for t in cell.geometry)` reconstructs a
    /// readable geometry expression.
    fn __str__(&self) -> String {
        self.text.clone()
    }
}

/// A problem recorded while parsing; the offending bytes are still preserved.
#[pyclass(unsendable, module = "migjorn")]
struct Diagnostic {
    #[pyo3(get)]
    severity: String,
    #[pyo3(get)]
    message: String,
    #[pyo3(get)]
    start: usize,
    #[pyo3(get)]
    end: usize,
}

#[pymethods]
impl Diagnostic {
    fn __repr__(&self) -> String {
        format!("Diagnostic({}: {:?})", self.severity, self.message)
    }
}

/// A dangling reference found by `Model.validate`.
#[pyclass(unsendable, module = "migjorn")]
struct Problem {
    #[pyo3(get)]
    kind: String,
    #[pyo3(get)]
    id: i64,
    #[pyo3(get)]
    cell: Option<i64>,
    #[pyo3(get)]
    surface: Option<i64>,
    #[pyo3(get)]
    card: Option<String>,
    #[pyo3(get)]
    message: String,
}

#[pymethods]
impl Problem {
    fn __repr__(&self) -> String {
        format!("Problem({:?})", self.message)
    }
    fn __str__(&self) -> String {
        self.message.clone()
    }
}

fn problem(p: &migjorn_core::Problem) -> Problem {
    use migjorn_core::Problem as P;
    let (kind, id, cell, surface, card) = match p {
        P::UndefinedSurface { cell, surface } => {
            ("surface".to_owned(), *surface, Some(*cell), None, None)
        }
        P::UndefinedMaterial { cell, material } => {
            ("material".to_owned(), *material, Some(*cell), None, None)
        }
        P::UndefinedCell { cell, referenced } => {
            ("cell".to_owned(), *referenced, Some(*cell), None, None)
        }
        P::UndefinedUniverse { cell, universe } => {
            ("universe".to_owned(), *universe, Some(*cell), None, None)
        }
        P::UndefinedTransform { surface, transform } => (
            "transform".to_owned(),
            *transform,
            None,
            Some(*surface),
            None,
        ),
        P::UndefinedInDataCard { card, kind, id } => {
            (kind.to_string(), *id, None, None, Some(card.clone()))
        }
    };
    Problem {
        kind,
        id,
        cell,
        surface,
        card,
        message: p.to_string(),
    }
}

/// A cell's geometry as a tree, MCNP's precedence applied.
#[pyclass(unsendable, eq, module = "migjorn")]
#[derive(Clone, PartialEq)]
struct Expr {
    inner: migjorn_core::Expr,
}

#[pymethods]
impl Expr {
    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            migjorn_core::Expr::Surface(_) => "surface",
            migjorn_core::Expr::Complement(_) => "complement",
            migjorn_core::Expr::And(_) => "and",
            migjorn_core::Expr::Or(_) => "or",
            migjorn_core::Expr::Not(_) => "not",
        }
    }
    #[getter]
    fn operands(&self) -> Vec<Expr> {
        let wrap = |e: &migjorn_core::Expr| Expr { inner: e.clone() };
        match &self.inner {
            migjorn_core::Expr::And(items) | migjorn_core::Expr::Or(items) => {
                items.iter().map(wrap).collect()
            }
            migjorn_core::Expr::Not(e) => vec![wrap(e)],
            _ => Vec::new(),
        }
    }
    #[getter]
    fn surface(&self) -> Option<i64> {
        match &self.inner {
            migjorn_core::Expr::Surface(r) => Some(r.signed_id()),
            _ => None,
        }
    }
    #[getter]
    fn facet(&self) -> Option<u8> {
        match &self.inner {
            migjorn_core::Expr::Surface(r) => r.facet,
            _ => None,
        }
    }
    #[getter]
    fn cell(&self) -> Option<i64> {
        match &self.inner {
            migjorn_core::Expr::Complement(n) => Some(*n),
            _ => None,
        }
    }
    fn __repr__(&self) -> String {
        format!("Expr({:?})", self.inner.to_string())
    }
    fn __str__(&self) -> String {
        self.inner.to_string()
    }
}

// ===========================================================================
// Module
// ===========================================================================

/// Parse MCNP input text into a `Model`. Never raises on malformed input —
/// problems are collected in `Model.diagnostics` and the bytes are preserved.
/// Equivalent to `Model(text)`.
#[pyfunction]
fn parse(text: &str) -> Model {
    Model::new(text)
}

#[pymodule]
fn migjorn(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_class::<Model>()?;
    m.add_class::<Cell>()?;
    m.add_class::<Surface>()?;
    m.add_class::<Material>()?;
    m.add_class::<Transform>()?;
    m.add_class::<DataCard>()?;
    m.add_class::<Fill>()?;
    m.add_class::<TransformSpec>()?;
    m.add_class::<Affine>()?;
    m.add_class::<KeywordEntry>()?;
    m.add_class::<BinRef>()?;
    m.add_class::<TallyBin>()?;
    m.add_class::<CellParam>()?;
    m.add_class::<GeometryTerm>()?;
    m.add_class::<Diagnostic>()?;
    m.add_class::<Problem>()?;
    m.add_class::<Expr>()?;
    m.add_class::<UniverseGraph>()?;
    m.add_class::<Placement>()?;
    m.add("MergeError", m.py().get_type::<MergeError>())?;
    m.add("ReadError", m.py().get_type::<ReadError>())?;
    Ok(())
}
