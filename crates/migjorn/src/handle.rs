//! Mutable handles: one card of a model, open for editing.
//!
//! A handle is `(&mut Model, slot)`. Every edit splices that one card's text
//! and re-tokenizes only it; ids the edit changes are re-indexed at once, so
//! the next lookup sees them. Read the card through [`CellMut::view`] and the
//! like.

use migjorn_syntax::CardKind;

use crate::edit::EditError;
use crate::model::Model;
use crate::param::{Fill, TransformSpec};
use crate::view::{Cell, DataCard, Material, Surface, Transform};

macro_rules! handle {
    ($name:ident, $view:ident, $doc:literal) => {
        #[doc = $doc]
        pub struct $name<'a> {
            model: &'a mut Model,
            slot: u32,
        }

        impl<'a> $name<'a> {
            pub(crate) fn new(model: &'a mut Model, slot: u32) -> Self {
                Self { model, slot }
            }

            /// The stable slot of the card.
            pub fn slot(&self) -> u32 {
                self.slot
            }

            /// The card as it reads now.
            pub fn view(&self) -> $view<'_> {
                $view::new(self.model, self.slot)
            }

            /// Replace the whole card with `text` (one card; the line
            /// terminator is normalized to the file's). Ids are re-indexed,
            /// so a new id is found by the next lookup.
            pub fn set_text(&mut self, text: &str) -> Result<(), EditError> {
                self.model.replace_card_text(self.slot, text)
            }

            /// Append an inline `$` comment before the line terminator; a `$`
            /// is added unless `text` starts with one.
            pub fn append_comment(&mut self, text: &str) -> Result<(), EditError> {
                self.model.append_inline_comment(self.slot, text)
            }

            /// Remove the card. Its id leaves the index; other cards and their
            /// slots are untouched.
            pub fn remove(self) -> bool {
                self.model.remove_card(self.slot)
            }
        }

        /// As the view prints: the card's text.
        impl std::fmt::Debug for $name<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(&self.view(), f)
            }
        }
    };
}

handle!(
    CellMut,
    Cell,
    "A cell card, open for editing: see [`Model::cell_mut`]."
);
handle!(
    SurfaceMut,
    Surface,
    "A surface card, open for editing: see [`Model::surface_mut`]."
);
handle!(
    MaterialMut,
    Material,
    "An `Mn` card, open for editing: see [`Model::material_mut`]."
);
handle!(
    TransformMut,
    Transform,
    "A `TRn` card, open for editing: see [`Model::transform_mut`]."
);
handle!(
    DataCardMut,
    DataCard,
    "Any data card, open for editing: see [`Model::data_card_mut_at`]."
);

impl CellMut<'_> {
    /// Rewrite this cell's own id. Unlike [`Model::renumber`], it does **not**
    /// move `#n` / `LIKE n BUT` references elsewhere: right for a cell nothing
    /// references yet (a clone just added), wrong otherwise — the references
    /// would dangle, which [`Model::validate`] reports.
    pub fn set_id(&mut self, id: i64) -> Result<(), EditError> {
        self.model.set_cell_id(self.slot, id)
    }

    /// Set the material, crossing the void boundary as needed: void → real
    /// inserts a `0` density for you to set next, real → void drops the
    /// density. Geometry and parameters are untouched.
    pub fn set_material(&mut self, material: i64) -> Result<(), EditError> {
        self.model.set_cell_material(self.slot, material)
    }

    /// Set the density. A void cell has no density field:
    /// [`EditError::NoSuchField`] (set the material first).
    pub fn set_density(&mut self, density: f64) -> Result<(), EditError> {
        self.model.set_cell_density(self.slot, density)
    }

    /// Set the value text of the parameter with this qualified key (`imp:n`,
    /// `vol`), case ignored, adding `key=value` when the cell has none (with
    /// the checks of [`CellMut::add_param`]).
    pub fn set_param(&mut self, key: &str, value: &str) -> Result<(), EditError> {
        self.model.set_cell_param(self.slot, key, value)
    }

    /// Append a parameter (`"imp:n=1"`) after the last value, before any
    /// trailing `$` comment. [`EditError::Invalid`] when the cell already has
    /// it (MCNP reads only one; change it with [`CellMut::set_param`]), or
    /// when a data card gives it for every cell (`IMP:N`, `U`, ...: MCNP
    /// rejects a parameter given both ways).
    pub fn add_param(&mut self, text: &str) -> Result<(), EditError> {
        self.model.add_cell_param(self.slot, text)
    }

    /// Set `U=`, or remove it with `None` (level 0).
    pub fn set_universe(&mut self, universe: Option<i64>) -> Result<(), EditError> {
        match universe {
            Some(u) => self.set_param("u", &u.to_string()),
            None => self.remove_param("u").map(drop),
        }
    }

    /// Set `LAT=` (`1` hexahedral, `2` hexagonal prism, `0` none), or remove
    /// it with `None`.
    pub fn set_lattice(&mut self, lattice: Option<u8>) -> Result<(), EditError> {
        match lattice {
            Some(l @ 0..=2) => self.set_param("lat", &l.to_string()),
            Some(l) => Err(EditError::Invalid(format!(
                "LAT is 1 (hexahedral), 2 (hexagonal prism) or 0, not {l}"
            ))),
            None => self.remove_param("lat").map(drop),
        }
    }

    /// Set the importance of `particle` (`"n"`, `"p"`), adding `imp:particle=`
    /// when no `IMP:` names it, or remove it with `None`. An `IMP:` naming
    /// several particles (`imp:n,p=1`) is not split: [`EditError::Invalid`];
    /// rewrite it with [`CellMut::set_param`].
    pub fn set_importance(
        &mut self,
        particle: &str,
        importance: Option<f64>,
    ) -> Result<(), EditError> {
        self.model
            .set_cell_importance(self.slot, particle, importance)
    }

    /// Remove the parameter with this qualified key, its `*` included.
    /// `Ok(false)` when there is none.
    pub fn remove_param(&mut self, key: &str) -> Result<bool, EditError> {
        self.model.remove_cell_param(self.slot, key)
    }

    /// Set the `FILL`, adding it if absent, or remove it with `None`. Written
    /// as [`Fill::to_param`] renders it; [`EditError::Invalid`] if its inline
    /// transforms mix degrees and cosines, or if a `FILL` data card gives it
    /// for every cell.
    pub fn set_fill(&mut self, fill: Option<&Fill>) -> Result<(), EditError> {
        let text = match fill {
            None => return self.remove_param("fill").map(drop),
            Some(f) => f.to_param().ok_or_else(|| {
                EditError::Invalid(
                    "a FILL cannot mix inline transforms in degrees and cosines".into(),
                )
            })?,
        };
        self.model.set_cell_keyword(self.slot, "fill", &text)
    }

    /// Set the `TRCL`, adding it if absent, or remove it with `None`. An
    /// inline transform in degrees is written as `*TRCL`.
    pub fn set_trcl(&mut self, trcl: Option<&TransformSpec>) -> Result<(), EditError> {
        let Some(t) = trcl else {
            return self.remove_param("trcl").map(drop);
        };
        let star = matches!(t, TransformSpec::Inline { degrees: true, .. });
        let text = format!("{}trcl={t}", if star { "*" } else { "" });
        self.model.set_cell_keyword(self.slot, "trcl", &text)
    }

    /// Replace the whole geometry expression with `text`. Material, density
    /// and parameters are untouched.
    pub fn set_geometry(&mut self, text: &str) -> Result<(), EditError> {
        self.model.set_cell_geometry(self.slot, text)
    }

    /// Replace one term of [`Cell::geometry`] by position: `"124"` for a
    /// surface, `"#457"` for a complement. The term count is unchanged.
    pub fn set_geometry_term(&mut self, position: usize, text: &str) -> Result<(), EditError> {
        self.model.set_geometry_term(self.slot, position, text)
    }

    /// Insert a term into [`Cell::geometry`] at `position`, as `Vec::insert`
    /// does: `position == len` appends. Wrapping in parentheses, adding a
    /// union or a complement all compose from this; hashing a cell with
    /// cell 123:
    ///
    /// ```
    /// let mut model = migjorn::parse("t\n1 0 -1 2 imp:n=1\n\n1 so 5\n2 px 0\n\n");
    /// let mut cell = model.cell_mut(1).unwrap();
    /// let n = cell.view().geometry().len();
    /// cell.insert_geometry_term(0, "(").unwrap();
    /// cell.insert_geometry_term(n + 1, ")").unwrap();
    /// cell.insert_geometry_term(n + 2, "#123").unwrap();
    /// assert_eq!(cell.view().geometry_text(), "( -1 2 ) #123");
    /// ```
    pub fn insert_geometry_term(&mut self, position: usize, text: &str) -> Result<(), EditError> {
        self.model.insert_geometry_term(self.slot, position, text)
    }
}

impl SurfaceMut<'_> {
    /// Rewrite this surface's own id (a `+` white marker is kept). Unlike
    /// [`Model::renumber`], references in cell geometry do not move.
    pub fn set_id(&mut self, id: i64) -> Result<(), EditError> {
        self.model.set_surface_id(self.slot, id)
    }

    /// Set or clear the `*` reflective marker. Setting it clears a `+` white
    /// marker: MCNP allows one or the other.
    pub fn set_reflective(&mut self, value: bool) -> Result<(), EditError> {
        self.model.set_surface_reflective(self.slot, value)
    }

    /// Set or clear the `+` white marker. Setting it clears a `*` reflective
    /// marker.
    pub fn set_white(&mut self, value: bool) -> Result<(), EditError> {
        self.model.set_surface_white(self.slot, value)
    }

    /// Set one coefficient, by position in [`Surface::coeffs`]. When the
    /// coefficients use shortcuts (`2R`), the list is rewritten in full.
    pub fn set_coeff(&mut self, index: usize, value: f64) -> Result<(), EditError> {
        self.model.set_surface_coeff(self.slot, index, value)
    }

    /// Replace every coefficient. The same count rewrites each token in place,
    /// keeping its spacing; a different count rewrites the list.
    /// [`EditError::Invalid`] for a count MCNP rejects for the mnemonic
    /// (`SO` takes 1, `BOX` 9 or 12, ...).
    pub fn set_coeffs(&mut self, values: &[f64]) -> Result<(), EditError> {
        self.model.set_surface_coeffs(self.slot, values)
    }

    /// Set the transform number (negative for periodic), inserting the field
    /// if absent, or remove it with `None`.
    pub fn set_transform(&mut self, transform: Option<i64>) -> Result<(), EditError> {
        self.model.set_surface_transform(self.slot, transform)
    }
}

impl MaterialMut<'_> {
    /// Rewrite this material's own number (`m1` → `m501`, the case kept).
    /// Cell material fields and `MTn`/`MXn` cards do not move.
    pub fn set_id(&mut self, id: i64) -> Result<(), EditError> {
        self.model.set_material_id(self.slot, id)
    }

    /// Set the fraction of entry `entry` (0-based); negative is by weight.
    pub fn set_fraction(&mut self, entry: usize, value: f64) -> Result<(), EditError> {
        self.model.set_material_fraction(self.slot, entry, value)
    }

    /// Set the ZAID of entry `entry`, library suffix included (`"1001.80c"`).
    pub fn set_zaid(&mut self, entry: usize, zaid: &str) -> Result<(), EditError> {
        self.model.set_material_zaid(self.slot, entry, zaid)
    }

    /// Append a `zaid fraction` entry after the last one, before any keyword.
    /// Find an entry's index with [`Material::entry_index`].
    pub fn add_entry(&mut self, zaid: &str, fraction: f64) -> Result<(), EditError> {
        self.model.add_material_entry(self.slot, zaid, fraction)
    }

    /// Remove entry `entry` (0-based), ZAID and fraction.
    pub fn remove_entry(&mut self, entry: usize) -> Result<(), EditError> {
        self.model.remove_material_entry(self.slot, entry)
    }

    /// Set a keyword after the entries (`"nlib"`, `".80c"`), replacing its
    /// value or appending `name=value`. [`EditError::Invalid`] for a keyword
    /// MCNP does not know on a material.
    pub fn set_keyword(&mut self, name: &str, value: &str) -> Result<(), EditError> {
        self.model.set_material_keyword(self.slot, name, value)
    }

    /// Remove a keyword and its value; `Ok(false)` when absent.
    pub fn remove_keyword(&mut self, name: &str) -> Result<bool, EditError> {
        self.model.remove_material_keyword(self.slot, name)
    }
}

impl DataCardMut<'_> {
    /// Replace the values after the name (and `:particle`) with `words`,
    /// separated by spaces; no words removes them. A trailing `$` comment is
    /// kept, but comments and continuations among the old values go.
    ///
    /// ```
    /// let mut model = migjorn::parse("t\n1 0 -1 imp:n=1\n\n1 so 5\n\nf4:n 1\n");
    /// let slot = model.data_card("f4").unwrap().slot();
    /// model.data_card_mut_at(slot).unwrap().set_words(&["1", "2", "T"]).unwrap();
    /// assert!(model.to_source().ends_with("f4:n 1 2 T\n"));
    /// ```
    pub fn set_words(&mut self, words: &[&str]) -> Result<(), EditError> {
        self.model.set_data_words(self.slot, words)
    }

    /// Set keyword `name` of a keyword card (`SDEF`, `FMESH`, ...) to
    /// `value`, `keywords` being the card's keyword set as for
    /// [`DataCard::keyword_entries`]: its values are replaced in place, or
    /// `name=value` is appended. [`EditError::Invalid`] if `name` is not in
    /// `keywords` or the card's entries cannot be read.
    ///
    /// ```
    /// let mut model = migjorn::parse("t\n1 0 -1 imp:n=1\n\n1 so 5\n\nsdef pos=0 0 0 erg=14\n");
    /// let slot = model.data_card("sdef").unwrap().slot();
    /// let keys = ["pos", "erg", "par"];
    /// let mut sdef = model.data_card_mut_at(slot).unwrap();
    /// sdef.set_keyword("erg", "2.5", &keys).unwrap();
    /// sdef.set_keyword("par", "n", &keys).unwrap();
    /// assert!(model.to_source().ends_with("sdef pos=0 0 0 erg=2.5 par=n\n"));
    /// ```
    pub fn set_keyword(
        &mut self,
        name: &str,
        value: &str,
        keywords: &[&str],
    ) -> Result<(), EditError> {
        self.model
            .set_data_keyword(self.slot, name, value, keywords)
    }

    /// Remove keyword `name` and its values; `Ok(false)` when absent.
    pub fn remove_keyword(&mut self, name: &str, keywords: &[&str]) -> Result<bool, EditError> {
        self.model.remove_data_keyword(self.slot, name, keywords)
    }
}

impl TransformMut<'_> {
    /// Rewrite this transform's own number (`tr1` → `tr501`, `*` and case
    /// kept). Surface and cell references do not move.
    pub fn set_id(&mut self, id: i64) -> Result<(), EditError> {
        self.model.set_transform_id(self.slot, id)
    }

    /// Replace the values after the name. The same count rewrites each token
    /// in place; a different count rewrites the list.
    pub fn set_values(&mut self, values: &[f64]) -> Result<(), EditError> {
        self.model.set_transform_values(self.slot, values)
    }
}

impl Model {
    /// The cell with this id, open for editing.
    pub fn cell_mut(&mut self, id: i64) -> Option<CellMut<'_>> {
        let slot = self.cell(id)?.slot();
        Some(CellMut::new(self, slot))
    }

    pub fn surface_mut(&mut self, id: i64) -> Option<SurfaceMut<'_>> {
        let slot = self.surface(id)?.slot();
        Some(SurfaceMut::new(self, slot))
    }

    pub fn material_mut(&mut self, id: i64) -> Option<MaterialMut<'_>> {
        let slot = self.material(id)?.slot();
        Some(MaterialMut::new(self, slot))
    }

    pub fn transform_mut(&mut self, id: i64) -> Option<TransformMut<'_>> {
        let slot = self.transform(id)?.slot();
        Some(TransformMut::new(self, slot))
    }

    /// The cell at a stable slot, open for editing; `None` if the slot was
    /// removed or is not a cell. To edit while walking the cells, collect
    /// their slots first:
    ///
    /// ```
    /// let mut model = migjorn::parse("t\n1 0 -1 imp:n=1\n2 0 1 imp:n=0\n\n1 so 5\n\n");
    /// let slots: Vec<u32> = model.cells().map(|c| c.slot()).collect();
    /// for slot in slots {
    ///     model.cell_mut_at(slot).unwrap().add_param("vol=1").unwrap();
    /// }
    /// assert_eq!(model.cell(2).unwrap().param("vol").unwrap().value, "1");
    /// ```
    pub fn cell_mut_at(&mut self, slot: u32) -> Option<CellMut<'_>> {
        self.cell_at(slot)?;
        Some(CellMut::new(self, slot))
    }

    pub fn surface_mut_at(&mut self, slot: u32) -> Option<SurfaceMut<'_>> {
        self.surface_at(slot)?;
        Some(SurfaceMut::new(self, slot))
    }

    pub fn material_mut_at(&mut self, slot: u32) -> Option<MaterialMut<'_>> {
        self.material_at(slot)?;
        Some(MaterialMut::new(self, slot))
    }

    pub fn transform_mut_at(&mut self, slot: u32) -> Option<TransformMut<'_>> {
        self.transform_at(slot)?;
        Some(TransformMut::new(self, slot))
    }

    pub fn data_card_mut_at(&mut self, slot: u32) -> Option<DataCardMut<'_>> {
        self.data_card_at(slot)?;
        Some(DataCardMut::new(self, slot))
    }

    /// Add a cell at the end of the cell block. Its id is indexed at once.
    /// Data cards holding one entry per cell are left as they are; see
    /// [`Model::per_cell_cards`].
    pub fn add_cell(&mut self, text: &str) -> Result<CellMut<'_>, EditError> {
        let slot = self.add_card(CardKind::Cell, text)?;
        Ok(CellMut::new(self, slot))
    }

    /// Add a surface at the end of the surface block. An `AREA` card is
    /// left as it is; see [`Model::per_surface_cards`].
    pub fn add_surface(&mut self, text: &str) -> Result<SurfaceMut<'_>, EditError> {
        let slot = self.add_card(CardKind::Surface, text)?;
        Ok(SurfaceMut::new(self, slot))
    }

    /// Add an `Mn` card at the end of the data block. [`EditError::Invalid`]
    /// if `text` is not one.
    pub fn add_material(&mut self, text: &str) -> Result<MaterialMut<'_>, EditError> {
        let slot = self.add_data_card_of(text, "an Mn material card", |m, s| {
            m.material_at(s).is_some()
        })?;
        Ok(MaterialMut::new(self, slot))
    }

    /// Add a `TRn` / `*TRn` card at the end of the data block.
    /// [`EditError::Invalid`] if `text` is not one.
    pub fn add_transform(&mut self, text: &str) -> Result<TransformMut<'_>, EditError> {
        let slot = self.add_data_card_of(text, "a TRn transform card", |m, s| {
            m.transform_at(s).is_some()
        })?;
        Ok(TransformMut::new(self, slot))
    }

    /// Add any data card at the end of the data block. An `Mn` or `TRn` card
    /// added this way is indexed all the same.
    pub fn add_data_card(&mut self, text: &str) -> Result<DataCardMut<'_>, EditError> {
        let slot = self.add_card(CardKind::Data, text)?;
        Ok(DataCardMut::new(self, slot))
    }

    fn add_data_card_of(
        &mut self,
        text: &str,
        what: &str,
        is: impl Fn(&Model, u32) -> bool,
    ) -> Result<u32, EditError> {
        let slot = self.add_card(CardKind::Data, text)?;
        if is(self, slot) {
            Ok(slot)
        } else {
            self.remove_card(slot);
            Err(EditError::Invalid(format!(
                "`{}` is not {what}",
                text.trim()
            )))
        }
    }
}
