"""Type stub for the `migjorn` extension module.

Kept in lockstep with the PyO3 surface in `src/lib.rs`; `tests/test_stub.py`
fails if they drift.

Handles (`Cell`, `Surface`, `Material`, `Transform`, `DataCard`) are live:
they resolve against current model state on every access, and using a handle
whose card was removed raises `ValueError`. Value objects (`Fill`,
`TransformSpec`, `Affine`, `KeywordEntry`, `TallyBin`, ...) are plain
copies: changing one changes nothing until it is assigned back.

Two handles are equal when they are onto the same card of the same model,
and hash accordingly.

A value that is present but cannot be read raises :class:`ReadError` (a
`ValueError`); an absent one is `None`. Values are read the way MCNP reads
them: shortcuts (`2R`, `3I`, `1.5M`, `2ILOG`, `J`) are expanded, and
transforms are built with MCNP's conventions.

An edit that MCNP would reject raises ``ValueError`` and changes nothing:
an added or replaced card that does not read, a coefficient count the
surface does not take, a cell parameter given twice or also given by a data
card.

What a card *is* reads as a property (``cell.universe``, ``card.values``;
a property may raise :class:`ReadError`); what takes arguments or changes
the model is a method. Model-wide collections (``cells()``,
``validate()``) are methods returning fresh lists.
"""

from os import PathLike
from typing import TypeAlias

__version__: str

Mapping: TypeAlias = dict[int, int]
"""Old id -> new id; ids absent from it are left unchanged."""

IdKind: TypeAlias = str
"""One of ``"cell"``, ``"surface"``, ``"material"``, ``"transform"``,
``"universe"``, ``"tally"`` (a plural is accepted too)."""

Vec3: TypeAlias = tuple[float, float, float]

Value: TypeAlias = str | int | float
"""A value written onto a card: a ``str`` as it is, a number as MCNP reads
it back."""

Path: TypeAlias = str | PathLike[str]

def parse(text: str) -> Model:
    """Parse MCNP input text into a :class:`Model`. Never raises on malformed
    input — problems are collected in :attr:`Model.diagnostics` and the bytes
    are preserved. Equivalent to ``Model(text)``."""

class Model:
    """A parsed MCNP model: lossless, typed access, cheap iterative editing.

    ``parse(t).to_source() == t`` byte-for-byte, and stays lossless except at
    cards you edit. No operation re-parses the whole file, and reads always
    reflect the latest edit with no explicit flush.
    """

    def __init__(self, text: str) -> None:
        """Parse MCNP input ``text`` (see :func:`parse`)."""

    @staticmethod
    def from_file(path: Path) -> Model:
        """Read and parse the file at ``path`` (UTF-8). Raises ``OSError``
        (``FileNotFoundError``, ...) if it cannot be read."""

    @staticmethod
    def from_data_cards(text: str) -> Model:
        """A model whose only content cards are data cards, for folding a
        project's own data cards (``sdef``, ``mode``, materials, ...) into a
        :meth:`merge` without hand-building the empty cell and surface
        blocks that make them land there."""

    def to_source(self) -> str:
        """Re-emit the model as MCNP text — byte-identical to the input when
        unedited, and identical except at edited cards otherwise."""

    def save(self, path: Path) -> None:
        """Write :meth:`to_source` to ``path``, one card at a time."""

    def copy(self) -> Model:
        """An independent copy: editing one leaves the other as it was.
        ``copy.copy`` and ``copy.deepcopy`` do the same, and a model pickles
        as its source text."""

    def __copy__(self) -> Model: ...
    def __deepcopy__(self, memo: object) -> Model: ...
    def __reduce__(self) -> tuple[type[Model], tuple[str]]: ...
    @property
    def diagnostics(self) -> list[Diagnostic]:
        """Problems found while parsing (unrecognised tokens, malformed cards,
        unreadable values). Empty on clean input; a model with diagnostics
        still round-trips."""

    @property
    def title(self) -> str | None:
        """The model's title line, or ``None`` if the model has no title card.
        Assigning replaces it, creating one — after a leading ``MESSAGE``
        block, if any — when none exists."""

    @title.setter
    def title(self, value: str) -> None: ...
    @property
    def num_cells(self) -> int:
        """Number of cell cards (cheaper than ``len(model.cells())``)."""

    @property
    def num_surfaces(self) -> int:
        """Number of surface cards."""

    @property
    def num_materials(self) -> int:
        """Number of ``Mn`` material cards."""

    @property
    def num_transforms(self) -> int:
        """Number of ``TRn`` / ``*TRn`` transform cards."""

    def cell(self, id: int) -> Cell | None:
        """The cell with this id, or ``None``. O(1)."""

    def surface(self, id: int) -> Surface | None:
        """The surface with this id, or ``None``. O(1)."""

    def material(self, id: int) -> Material | None:
        """The ``Mn`` material with this id, or ``None``. O(1)."""

    def transform(self, id: int) -> Transform | None:
        """The ``TRn`` transform with this id, or ``None``. O(1)."""

    def cells(self) -> list[Cell]:
        """All cells, in file order."""

    def surfaces(self) -> list[Surface]:
        """All surfaces, in file order."""

    def materials(self) -> list[Material]:
        """All ``Mn`` material cards, in file order."""

    def transforms(self) -> list[Transform]:
        """All ``TRn`` / ``*TRn`` transform cards, in file order."""

    def data_card(self, name: str) -> DataCard | None:
        """The first data card with this name, case ignored: ``"sdef"``,
        ``"f4"``, ``"fmesh14"``, ``"m1"``. A ``:particle`` in ``name`` must
        match too (``"imp:n"``); without one, any particle does. A leading
        ``*`` is ignored. Walks the data block."""

    def data_cards(self, mnemonic: str | None = None) -> list[DataCard]:
        """All data cards, in file order, ``Mn`` and ``TRn`` included; with
        ``mnemonic``, only those whose :attr:`DataCard.mnemonic` it is
        (``"f"`` for every ``Fn`` tally, ``"fmesh"``), case ignored."""

    def cell_parameter_cards(self) -> list[DataCard]:
        """Data cards that set or change what the cell cards say (``IMP``,
        ``U``, ``FILL``, ``TRCL``, ``LAT``, a vertical-format card naming one,
        and ``READ``). When there are any, the cell getters may not be what
        MCNP uses."""

    def read_files(self) -> list[str]:
        """The files ``READ FILE=`` cards name, in file order, in any block.
        migjorn does not follow them: cards defined there are not in this
        model."""

    def add_cell(self, text: str, after: int | None = None) -> Cell:
        """Add a cell card and return a handle to it. Appended to the cell
        block, or placed right after cell ``after`` — e.g. a clone next to
        its source::

            clone = model.add_cell(source.text, after=source.id)
            clone.set_id(new_id)

        Raises ``ValueError`` if there is no cell block, no cell ``after``,
        or ``text`` does not read as a cell (see :attr:`Cell.well_formed`).
        Data cards holding one entry per cell (``IMP:n``, ``VOL``, ``U``, a
        vertical-format block, ...) are left as they are: a ``UserWarning``
        names them when there are any."""

    def add_surface(self, text: str, after: int | None = None) -> Surface:
        """Add a surface card at the end of the surface block, or right
        after surface ``after``. Raises ``ValueError`` if ``text`` does not
        read as a surface MCNP accepts (a coefficient count its mnemonic does
        not take included). An ``AREA`` card is left as it is: a
        ``UserWarning`` says so when there is one."""

    def add_material(self, text: str, after: int | None = None) -> Material:
        """Add an ``Mn`` card at the end of the data block, or right after
        material ``after``. Raises ``ValueError`` if ``text`` is not one, or
        has an unreadable entry."""

    def add_transform(self, text: str, after: int | None = None) -> Transform:
        """Add a ``TRn`` card at the end of the data block, or right after
        transform ``after``. Raises ``ValueError`` if ``text`` is not one, or
        not one MCNP builds a transform from."""

    def add_data_card(
        self, text: str, after: DataCard | Material | Transform | None = None
    ) -> DataCard:
        """Add any data card at the end of the data block, or right after
        the data card ``after`` (an ``Mn`` or ``TRn`` added this way is
        indexed all the same)."""

    def renumber(self, kind: IdKind, mapping: Mapping) -> list[str]:
        """Renumber one family of ids: every definition **and** every
        reference to it, together.

        - ``"cell"``: cell ids, ``#n``, ``LIKE n``, cell tally bins, ``CFn``,
          ``FUn`` after ``FTn ICD``, ``SDEF CEL=``/``CCC=`` and the source
          distributions they name, ``SSR``/``SSW``, ``PTRAC CELL=``,
          ``PERTn CELL=``, ``WWG``, ``HISTP``, vertical-format rows.
        - ``"surface"``: surface ids (``+`` kept), geometry senses, surface
          tally bins, ``SFn``, ``FSn``, ``SDEF SUR=``, ``SSR``/``SSW``,
          ``PTRAC SURFACE=``.
        - ``"material"``: ``Mn``, ``MTn``/``MXn``, cell material fields,
          ``FMn`` materials, ``PERTn MAT=``.
        - ``"transform"``: ``TRn``, surface transform fields, ``TRCL=n`` and
          ``FILL=u (n)``, the ``TRCL``/``FILL`` data cards, ``FMESHn TR=``,
          ``SDEF TR=``, ``SSR TR=``.
        - ``"universe"``: ``U=``, single and lattice-array ``FILL=``, the
          ``U``/``FILL`` data cards.
        - ``"tally"``: the number of every tally-family card, ``PTRAC
          TALLY=``, ``WWG``, ``TALNP``.

        Returns the references of this kind that could not be followed and
        were left as written (an ``xM`` among ids, a ``T`` source
        distribution, ...), one message each. Empty means every reference
        moved."""

    def offset(self, kind: IdKind, delta: int) -> list[str]:
        """Shift every id of a family by ``delta``, references included (see
        :meth:`renumber`, including what it returns)."""

    def validate(self) -> list[Problem]:
        """Dangling references, one :class:`Problem` each: a cell pointing at
        an undefined surface / material / cell / universe (lattice arrays
        included), a surface at an undefined transform, or a data card at an
        undefined cell, surface, material, transform, universe or tally (every
        reference :meth:`renumber` follows). Empty means every reference
        resolves."""

    def universe_ids(self) -> list[int]:
        """The distinct universe ids declared by cells (``U=``) or by a ``U``
        data card, ascending."""

    def universe_graph(self) -> UniverseGraph:
        """The universe structure: each universe's cells, the cells that fill
        it and with which transforms, and which universes the top level
        reaches. Reads the cell cards (a ``LIKE n BUT`` cell inherits ``U``,
        ``FILL``, ``TRCL`` and ``LAT`` from its base); warns, with
        ``UserWarning``, if data cards may set those too. Does not count
        instances or compose global transforms: a lattice's count depends on
        geometry, and each nesting path has its own transform (compose them
        with :meth:`Affine.then`)."""

    def extract_universe(self, u: int) -> Model:
        """A standalone model of universe ``u``'s cells and the surfaces,
        materials and transforms they use; ``0`` is level 0 (no ``U=``). Does
        not recurse into filled universes — see :meth:`extract_cells`."""

    def extract_cells(self, ids: list[int]) -> Model:
        """A standalone model of the given cells and everything they need:
        their surfaces, materials and transforms, plus — recursively — any
        cell reached through a ``FILL`` (lattice arrays included), a
        ``LIKE n BUT`` base or a ``#n`` complement. Unknown ids are ignored."""

    def clear_data_cards(self) -> None:
        """Drop the data block in place, keeping title, cells and surfaces —
        e.g. before merging a component without its own materials and
        transforms."""

    def merge(self, others: list[Model]) -> None:
        """Fold the cells, surfaces and data cards of ``others`` into this
        model. Raises :class:`MergeError` (changing nothing) if any cell /
        surface / material / transform id is shared across the models."""

class Cell:
    """A live handle onto a cell card."""

    @property
    def id(self) -> int | None:
        """The cell id, or ``None`` if it cannot be read. Not assignable:
        :meth:`Model.renumber` moves an id and every reference to it,
        :meth:`set_id` this card's alone."""

    def set_id(self, id: int) -> None:
        """Rewrite *only this card's* id — unlike :meth:`Model.renumber`,
        ``#n`` and ``LIKE n BUT`` references do not move. Right for a cell
        nothing references yet (a clone just added); otherwise the references
        dangle, which :meth:`Model.validate` reports."""

    @property
    def material(self) -> int | None:
        """The material number; ``0`` is void. Assigning crosses the void
        boundary as needed: void → real inserts a ``0`` density to set next,
        real → void drops the density."""

    @material.setter
    def material(self, value: int) -> None: ...
    @property
    def density(self) -> float | None:
        """The density (negative: g/cm³, positive: atoms/b·cm), or ``None``
        for a void cell. Assigning on a void cell raises ``ValueError``."""

    @density.setter
    def density(self, value: float) -> None: ...
    @property
    def is_void(self) -> bool:
        """``True`` when the material number is ``0``."""

    @property
    def like(self) -> int | None:
        """The base cell of a ``LIKE n BUT`` card, or ``None``."""

    @property
    def universe(self) -> int | None:
        """``U=``, or ``None`` (level 0). Raises :class:`ReadError` if
        unreadable. Assigning sets it (added if absent); ``None`` removes it.
        Raises ``ValueError`` when a ``U`` data card gives every cell's."""

    @universe.setter
    def universe(self, value: int | None) -> None: ...
    @property
    def lattice(self) -> int | None:
        """``LAT=``: 1 (hexahedral), 2 (hexagonal) or 0, or ``None``.
        Assignable like :attr:`universe`."""

    @lattice.setter
    def lattice(self, value: int | None) -> None: ...
    @property
    def material_override(self) -> int | None:
        """``MAT=`` of a ``LIKE n BUT`` cell, or ``None``."""

    @property
    def density_override(self) -> float | None:
        """``RHO=`` of a ``LIKE n BUT`` cell, or ``None``."""

    def importance(self, particle: str) -> float | None:
        """The importance of ``particle`` (``"n"``, ``"p"``) from the first
        ``IMP:`` naming it, or ``None``."""

    def set_importance(self, particle: str, value: float | None) -> None:
        """Set the importance of ``particle``, adding ``imp:particle=`` when
        no ``IMP:`` names it; ``None`` removes it. Raises ``ValueError`` for
        an ``IMP:`` naming several particles (``imp:n,p``: rewrite it with
        :meth:`set_param`) or when an ``IMP:`` data card gives it."""

    @property
    def fill(self) -> Fill | None:
        """``FILL`` / ``*FILL``: one universe or a lattice array, shortcuts
        expanded as MCNP reads them; ``None`` when absent. Assign a
        :class:`Fill` to set it (added if absent), ``None`` to remove it."""

    @fill.setter
    def fill(self, value: Fill | None) -> None: ...
    @property
    def trcl(self) -> TransformSpec | None:
        """``TRCL`` / ``*TRCL``, or ``None``. Assign a :class:`TransformSpec`
        to set it, ``None`` to remove it."""

    @trcl.setter
    def trcl(self, value: TransformSpec | None) -> None: ...
    @property
    def signed_surfaces(self) -> list[int]:
        """Surfaces referenced by the geometry, in file order, with their
        sense; a facet counts as its macrobody."""

    @property
    def surface_ids(self) -> list[int]:
        """Surface numbers referenced, without sense. Surfaces inside a
        ``#( ... )`` region count; a bare ``#n`` (a cell) does not."""

    @property
    def cell_refs(self) -> list[int]:
        """Cells referenced by a ``#n`` complement, plus a ``LIKE n`` base."""

    @property
    def params(self) -> list[CellParam]:
        """The keyword parameters (``imp:n=1``, ``vol=3``, ...), in order."""

    def param(self, key: str) -> CellParam | None:
        """The parameter with this qualified key (``imp:n``, ``vol``), case
        ignored, or ``None``."""

    def set_param(self, key: str, value: Value) -> None:
        """Set the value of the parameter with this qualified key (``imp:n``,
        ``vol``), adding ``key=value`` when the cell has none (with the checks
        of :meth:`add_param`)."""

    def add_param(self, text: str) -> None:
        """Append a parameter (``"imp:n=1"``) after the last value and before
        any trailing ``$`` comment. Raises ``ValueError`` when the cell
        already has it (an ``IMP:`` sharing a particle included: change it
        with :meth:`set_param`), or when a data card gives it for every cell
        (``IMP:N``, ``U``, ``FILL``, ``TRCL``, ``LAT``, a vertical-format
        column), which MCNP rejects."""

    def remove_param(self, key: str) -> bool:
        """Remove the parameter with this qualified key; ``True`` if one was
        removed. A continuation line it leaves empty goes too."""

    @property
    def geometry(self) -> list[GeometryTerm]:
        """The geometry expression as a flat list of terms: signed surfaces,
        ``#n``/``#`` complements, ``(``, ``)``, ``:``. Addressed by position
        by :meth:`set_geometry_term` / :meth:`insert_geometry_term`."""

    @property
    def geometry_expr(self) -> Expr:
        """The geometry as a tree, MCNP's precedence applied. Raises
        :class:`ReadError` for a geometry that does not read (and for a
        ``LIKE n BUT`` cell, which has none of its own)."""

    @property
    def geometry_text(self) -> str:
        """The geometry expression's exact source text, trimmed. Assigning
        replaces the whole expression."""

    @geometry_text.setter
    def geometry_text(self, value: str) -> None: ...
    def set_geometry_term(self, position: int, text: str) -> None:
        """Replace the term at ``position`` of :attr:`geometry` (negative
        counts from the end) with ``text``: ``"124"``, ``"#457"``."""

    def insert_geometry_term(self, position: int, text: str) -> None:
        """Insert a term at ``position`` of :attr:`geometry`, like
        ``list.insert``. Hashing a cell's geometry with cell 123::

            n = len(cell.geometry)          # read once, before any insert
            cell.insert_geometry_term(0, "(")
            cell.insert_geometry_term(n + 1, ")")
            cell.insert_geometry_term(n + 2, "#123")"""

    def append_comment(self, text: str) -> None:
        """Append an inline ``$`` comment before the line terminator."""

    @property
    def well_formed(self) -> bool:
        """Whether the card reads in full; :attr:`diagnostics` says why not."""

    @property
    def diagnostics(self) -> list[Diagnostic]:
        """This card's problems as it reads now; offsets are in :attr:`text`."""

    @property
    def line(self) -> int:
        """The 1-based line of the card's first token in :meth:`Model.to_source`.
        The first read after an edit places every card in one pass over the
        text; later reads are O(1) until the next edit.
        """

    @property
    def comments(self) -> list[str]:
        """The inline ``$`` comments, in order: the text after each ``$``,
        trimmed (no line terminator or carriage return)."""

    @property
    def header(self) -> list[str]:
        """The ``c`` comment lines directly above the card (no blank line
        between), each the text after the ``c``, trimmed. A comment block
        followed by a blank line is not any card's header."""

    @property
    def text(self) -> str:
        """The card's exact current source text. Assigning replaces the whole
        card; its id is re-indexed. Raises ``ValueError``, changing nothing,
        if the new text does not read as a cell."""

    @text.setter
    def text(self, value: str) -> None: ...
    def remove(self) -> bool:
        """Remove this card; ``False`` if it was already removed."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Surface:
    """A live handle onto a surface card."""

    @property
    def id(self) -> int | None:
        """The surface id. Not assignable: see :attr:`Cell.id`."""

    def set_id(self, id: int) -> None:
        """Rewrite *only this card's* id (a ``+`` white marker is kept);
        geometry references do not move."""
    @property
    def mnemonic(self) -> str | None:
        """The surface mnemonic as written (``SO``, ``PX``, ``RPP`` ...)."""

    @property
    def coeffs(self) -> list[float]:
        """The coefficients, shortcuts expanded (``2R``, ``1I``, ``2M``; a
        ``J`` is 0). Raises :class:`ReadError` if unreadable. Assigning a list
        replaces them all; ``ValueError`` for a count MCNP rejects for the
        mnemonic (``SO`` takes 1, ``BOX`` 9 or 12, ...)."""

    @coeffs.setter
    def coeffs(self, value: list[float]) -> None: ...
    def set_coeff(self, index: int, value: float) -> None:
        """Replace one coefficient (0-based)."""

    @property
    def transform(self) -> int | None:
        """The transform number (negative: periodic), or ``None``. Assign
        ``None`` to remove it."""

    @transform.setter
    def transform(self, value: int | None) -> None: ...
    @property
    def reflective(self) -> bool:
        """A leading ``*``. Setting it clears a ``+`` white marker."""

    @reflective.setter
    def reflective(self, value: bool) -> None: ...
    @property
    def white(self) -> bool:
        """A leading ``+``. Setting it clears a ``*`` reflective marker."""

    @white.setter
    def white(self, value: bool) -> None: ...
    def append_comment(self, text: str) -> None:
        """Append an inline ``$`` comment before the line terminator."""

    @property
    def well_formed(self) -> bool:
        """Whether the card reads in full."""

    @property
    def diagnostics(self) -> list[Diagnostic]:
        """This card's problems as it reads now."""

    @property
    def line(self) -> int:
        """The 1-based line of the card's first token.
        The first read after an edit places every card in one pass over the
        text; later reads are O(1) until the next edit.
        """

    @property
    def comments(self) -> list[str]:
        """The inline ``$`` comments, in order: the text after each ``$``,
        trimmed (no line terminator or carriage return)."""

    @property
    def header(self) -> list[str]:
        """The ``c`` comment lines directly above the card (no blank line
        between), each the text after the ``c``, trimmed. A comment block
        followed by a blank line is not any card's header."""

    @property
    def text(self) -> str:
        """The card's exact current source text. Assigning replaces it;
        ``ValueError``, changing nothing, if it does not read as a surface."""

    @text.setter
    def text(self, value: str) -> None: ...
    def remove(self) -> bool:
        """Remove this card; ``False`` if it was already removed."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

Entry: TypeAlias = int | str
"""A material entry: its index (negative counts from the end) or its ZAID,
as :meth:`Material.entry_index` finds it."""

class Material:
    """A live handle onto an ``Mn`` material card."""

    @property
    def id(self) -> int | None:
        """The material number. Not assignable: see :attr:`Cell.id`."""

    def set_id(self, id: int) -> None:
        """Rewrite *only this card's* number; cell material fields and
        ``MTn``/``MXn`` cards do not move."""
    @property
    def entries(self) -> list[tuple[str, float]]:
        """``(zaid, fraction)`` pairs, up to the first keyword. The ZAID keeps
        its library suffix; a negative fraction is by weight."""

    @property
    def keywords(self) -> dict[str, str]:
        """The keywords after the entries (``nlib``, ``gas``, ...), lowercased,
        to their value text."""

    def entry_index(self, zaid: str) -> int | None:
        """The index of the first entry with this ZAID, case ignored: as
        written (``"1001.80c"``), or without a library suffix (``"1001"``),
        which matches whatever the entry's suffix."""

    def set_fraction(self, entry: Entry, value: float) -> None:
        """Set the fraction of an entry; negative is by weight."""

    def set_zaid(self, entry: Entry, zaid: str) -> None:
        """Set the ZAID of an entry, library suffix included."""

    def add_entry(self, zaid: str, fraction: float) -> None:
        """Append a ``zaid fraction`` entry after the last one, before any
        keyword."""

    def remove_entry(self, entry: Entry) -> None:
        """Remove an entry, its ZAID and fraction."""

    def set_keyword(self, name: str, value: Value) -> None:
        """Set a keyword after the entries (``"nlib"``, ``"80c"``),
        replacing its value or appending ``name=value``. Raises
        ``ValueError`` for a keyword MCNP does not know on a material."""

    def remove_keyword(self, name: str) -> bool:
        """Remove a keyword and its value; ``False`` if absent."""

    def append_comment(self, text: str) -> None:
        """Append an inline ``$`` comment before the line terminator."""

    @property
    def well_formed(self) -> bool:
        """Whether every entry is a ``zaid fraction`` pair and every keyword
        one MCNP knows."""

    @property
    def diagnostics(self) -> list[Diagnostic]:
        """This card's problems as it reads now."""

    @property
    def line(self) -> int:
        """The 1-based line of the card's first token.
        The first read after an edit places every card in one pass over the
        text; later reads are O(1) until the next edit.
        """

    @property
    def comments(self) -> list[str]:
        """The inline ``$`` comments, in order: the text after each ``$``,
        trimmed (no line terminator or carriage return)."""

    @property
    def header(self) -> list[str]:
        """The ``c`` comment lines directly above the card (no blank line
        between), each the text after the ``c``, trimmed. A comment block
        followed by a blank line is not any card's header."""

    @property
    def text(self) -> str:
        """The card's exact current source text. Assigning replaces it;
        ``ValueError``, changing nothing, if it does not read as a material."""

    @text.setter
    def text(self, value: str) -> None: ...
    def remove(self) -> bool:
        """Remove this card; ``False`` if it was already removed."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Transform:
    """A live handle onto a ``TRn`` / ``*TRn`` transform card."""

    @property
    def id(self) -> int | None:
        """The transform number. Not assignable: see :attr:`Cell.id`."""

    def set_id(self, id: int) -> None:
        """Rewrite *only this card's* number; references do not move."""
    @property
    def degrees(self) -> bool:
        """``True`` for ``*TRn``: rotation entries are angles in degrees."""

    @property
    def values(self) -> list[float | None]:
        """The values after the name, shortcuts expanded; ``None`` for a
        value a ``J`` leaves at its default. Assigning a list replaces them."""

    @values.setter
    def values(self, value: list[float]) -> None: ...
    @property
    def affine(self) -> Affine:
        """The transform the card defines, built as MCNP builds it. Raises
        :class:`ReadError` for a card MCNP would reject."""

    def append_comment(self, text: str) -> None:
        """Append an inline ``$`` comment before the line terminator."""

    @property
    def well_formed(self) -> bool:
        """Whether MCNP builds a transform from the card."""

    @property
    def diagnostics(self) -> list[Diagnostic]:
        """This card's problems as it reads now."""

    @property
    def line(self) -> int:
        """The 1-based line of the card's first token.
        The first read after an edit places every card in one pass over the
        text; later reads are O(1) until the next edit.
        """

    @property
    def comments(self) -> list[str]:
        """The inline ``$`` comments, in order: the text after each ``$``,
        trimmed (no line terminator or carriage return)."""

    @property
    def header(self) -> list[str]:
        """The ``c`` comment lines directly above the card (no blank line
        between), each the text after the ``c``, trimmed. A comment block
        followed by a blank line is not any card's header."""

    @property
    def text(self) -> str:
        """The card's exact current source text. Assigning replaces it;
        ``ValueError``, changing nothing, if MCNP would not build it."""

    @text.setter
    def text(self, value: str) -> None: ...
    def remove(self) -> bool:
        """Remove this card; ``False`` if it was already removed."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class DataCard:
    """A live handle onto any data card, ``Mn`` and ``TRn`` included."""

    @property
    def name(self) -> str | None:
        """The name as written, number included: ``m1``, ``F4``, ``sdef``."""

    @property
    def mnemonic(self) -> str | None:
        """The alphabetic part of the name, lowercased: ``fmesh``, ``sdef``."""

    @property
    def number(self) -> int | None:
        """The number ending the name: ``FMESH14`` → ``14``; ``None`` if none."""

    @property
    def particle(self) -> str | None:
        """The ``:particle`` designator: ``n`` in ``F4:n``."""

    @property
    def starred(self) -> bool:
        """A leading ``*``."""

    @property
    def words(self) -> list[str]:
        """The words after the name, as written (comments and continuations
        skipped). Assigning a list replaces them all, single-spaced (a
        trailing ``$`` comment is kept, comments among the old words are
        not); an empty list removes them::

            model.data_card("f4").words = [1, 2, "T"]
            model.data_card("e4").words = [1e-6, "9log", 20]"""

    @words.setter
    def words(self, value: list[Value]) -> None: ...
    @property
    def values(self) -> list[float | None]:
        """The words after the name as numbers, shortcuts expanded; ``None``
        for a jumped value. Raises :class:`ReadError` for a word that is not a
        number — split keyword cards with :meth:`keyword_entries`."""

    def keyword_entries(self, keywords: list[str]) -> list[KeywordEntry]:
        """Split a keyword card (``FMESH``, ``SDEF``, ...) into ``keyword [=]
        values`` entries. ``keywords`` is the card's keyword set: a word in it
        (case ignored) starts an entry, any other word is a value, so
        ``GEOM=CYL`` is keyword ``geom`` with value ``CYL``. Raises
        :class:`ReadError` for a word before the first keyword or a keyword
        given twice."""

    def set_keyword(self, name: str, value: Value, keywords: list[str]) -> None:
        """Set keyword ``name`` of a keyword card to ``value``, ``keywords``
        being the card's keyword set as for :meth:`keyword_entries`: its
        values are replaced in place (the rest of the card, comments
        included, is kept), or ``name=value`` is appended::

            keys = ["pos", "erg", "par"]
            sdef.set_keyword("erg", 14.1, keys)

        Raises ``ValueError`` if ``name`` is not in ``keywords`` or the
        card's entries cannot be read."""

    def remove_keyword(self, name: str, keywords: list[str]) -> bool:
        """Remove keyword ``name`` and its values; ``False`` if absent."""

    def tally_bins(self) -> list[TallyBin]:
        """The bins of a tally card (``F1``, ``F2``, ``F4``, ``F6``, ``F7``,
        ``F8``, starred or not), as MCNP 6.2 makes them: a group ``(1 2)`` is
        one bin, a chain ``(8 9 < 7[0:1 0:0 0:0] < 3)`` one bin per cell and
        lattice element (the first level fastest), shortcuts are written out,
        and ``T`` is one bin, the last, wherever it is written::

            [str(b) for b in card.tally_bins()]
            # ['(8<7[0 0 0]<3)', '(9<7[0 0 0]<3)', '(8<7[1 0 0]<3)', ...]

        Raises :class:`ReadError` for any other card (``F5`` detectors
        included) and for bins MCNP rejects."""

    def append_comment(self, text: str) -> None:
        """Append an inline ``$`` comment before the line terminator."""

    @property
    def diagnostics(self) -> list[Diagnostic]:
        """This card's problems as it reads now."""

    @property
    def line(self) -> int:
        """The 1-based line of the card's first token.
        The first read after an edit places every card in one pass over the
        text; later reads are O(1) until the next edit.
        """

    @property
    def comments(self) -> list[str]:
        """The inline ``$`` comments, in order: the text after each ``$``,
        trimmed (no line terminator or carriage return)."""

    @property
    def header(self) -> list[str]:
        """The ``c`` comment lines directly above the card (no blank line
        between), each the text after the ``c``, trimmed. A comment block
        followed by a blank line is not any card's header."""

    @property
    def text(self) -> str:
        """The card's exact current source text. Assigning replaces the whole
        card; a material or transform id it defines is re-indexed."""

    @text.setter
    def text(self, value: str) -> None: ...
    def remove(self) -> bool:
        """Remove this card; ``False`` if it was already removed."""

    def __eq__(self, other: object) -> bool: ...
    def __hash__(self) -> int: ...

class Fill:
    """A cell's ``FILL`` value: one universe, or a lattice array."""

    def __init__(self, universe: int, transform: TransformSpec | None = None) -> None:
        """``FILL=universe``, with an optional transform."""

    @staticmethod
    def array(
        ranges: tuple[tuple[int, int], tuple[int, int], tuple[int, int]],
        entries: list[tuple[int, TransformSpec | None]],
    ) -> Fill:
        """A lattice array: three inclusive ``(lo, hi)`` index ranges and one
        ``(universe, transform)`` per element, i fastest."""

    @property
    def is_array(self) -> bool:
        """``True`` for the lattice-array form."""

    @property
    def universe(self) -> int | None:
        """The filled universe; ``None`` for an array."""

    @property
    def transform(self) -> TransformSpec | None:
        """A single fill's transform; ``None`` for an array or none."""

    @property
    def ranges(self) -> tuple[tuple[int, int], tuple[int, int], tuple[int, int]] | None:
        """An array's index ranges; ``None`` for a single fill."""

    @property
    def entries(self) -> list[tuple[int, TransformSpec | None]] | None:
        """An array's ``(universe, transform)`` entries; ``None`` for a
        single fill."""

    @property
    def universes(self) -> list[int]:
        """Every universe named, in order, sign as written."""

class TransformSpec:
    """A transform written on a cell (``TRCL``, a ``FILL`` group): a ``TRn``
    number, or inline values."""

    def __init__(self, number: int) -> None:
        """A reference to the ``TRn`` card ``number``."""

    @staticmethod
    def inline(values: list[float], degrees: bool = False) -> TransformSpec:
        """Inline values, ``o1 o2 o3 xx' yx' …`` as on a ``TR`` card;
        ``degrees`` for rotation entries given as angles."""

    @property
    def number(self) -> int | None:
        """The ``TRn`` number; ``None`` for inline values."""

    @property
    def values(self) -> list[float] | None:
        """The inline values; ``None`` for a ``TRn`` number."""

    @property
    def degrees(self) -> bool:
        """Inline rotation entries are angles (``*TRCL``, ``*FILL``)."""

    def affine(self, model: Model) -> Affine:
        """The transform this names, as MCNP builds it; a ``TRn`` number is
        looked up in ``model``."""

class Affine:
    """The map from an auxiliary frame (a ``TRn``'s, a filled universe's) to
    the main one: ``main = rotation · aux + translation``. Column ``k`` of
    ``rotation`` is auxiliary axis ``k`` in main coordinates; a reflection
    (determinant −1) is allowed, as MCNP allows it."""

    @staticmethod
    def identity() -> Affine:
        """The identity transform."""

    @staticmethod
    def from_mcnp(values: list[float], degrees: bool = False) -> Affine:
        """The transform MCNP builds from the values of a ``TR`` card:
        defaults for values left off, one vector completed into a frame the
        way MCNP does, a not-quite-orthonormal matrix renormalized as MCNP
        does, and ``m = -1`` honoured."""

    @property
    def rotation(self) -> tuple[Vec3, Vec3, Vec3]:
        """Row-major; column ``k`` is auxiliary axis ``k``."""

    @property
    def translation(self) -> Vec3:
        """The auxiliary origin in main coordinates."""

    @property
    def is_reflection(self) -> bool:
        """Whether the rotation has determinant −1."""

    def apply(self, point: Vec3) -> Vec3:
        """The main-frame point of an auxiliary-frame point."""

    def apply_inverse(self, point: Vec3) -> Vec3:
        """The auxiliary-frame point of a main-frame point."""

    def rotate(self, vector: Vec3) -> Vec3:
        """An auxiliary direction in main coordinates."""

    def then(self, outer: Affine) -> Affine:
        """``self``, then ``outer``: how nested placements compose."""

    def inverse(self) -> Affine:
        """The transform back from the main frame."""

class KeywordEntry:
    """One ``keyword [=] values`` entry of a data card."""

    @property
    def keyword(self) -> str:
        """The keyword as given to :meth:`DataCard.keyword_entries`."""

    @property
    def name(self) -> str:
        """The keyword as written on the card."""

    @property
    def words(self) -> list[str]:
        """The values as written."""

    @property
    def text(self) -> str:
        """The exact source text of the values."""

    @property
    def values(self) -> list[float | None]:
        """The values, shortcuts expanded; ``None`` for a jumped value."""

    @property
    def numbers(self) -> list[float]:
        """The values as numbers, shortcuts expanded; a ``J`` raises."""

class BinRef:
    """A cell or surface in a tally bin. ``str(ref)`` is how MCNP writes it:
    ``8``, ``5.2``, ``7[1 0 0]``."""

    @property
    def number(self) -> int:
        """The cell or surface number."""

    @property
    def facet(self) -> int | None:
        """A macrobody facet: ``2`` of ``5.2``."""

    @property
    def element(self) -> tuple[int, int, int] | None:
        """A lattice element, ``(1, 0, 0)`` of ``7[1 0 0]``; ``None`` for a
        plain cell, or a lattice cell given without an index (all of its
        elements)."""

class TallyBin:
    """One bin of a tally card, as MCNP makes it. ``str(bin)`` is the name
    MCNP's output gives it: ``1``, ``(1 2)``, ``(8<7[0 0 0]<3)``, ``T``.
    Bins compare and hash by value."""

    @property
    def is_total(self) -> bool:
        """The ``T`` bin: the union of the others."""

    @property
    def levels(self) -> list[list[BinRef]]:
        """The levels of the bin, from the one scored outwards; each is one
        cell or surface, or several scored as one. Empty for ``T``."""

    @property
    def first(self) -> BinRef | None:
        """The cell or surface scored, when the first level is a single one:
        what MCTAL files give for the bin. ``None`` for a group or ``T``."""

class CellParam:
    """One ``keyword[:particle][=]value`` entry on a cell card."""

    @property
    def key(self) -> str:
        """The keyword (``imp``, ``vol``, ``fill`` ...)."""

    @property
    def particle(self) -> str | None:
        """The particle designator after a ``:`` (``n`` in ``imp:n``)."""

    @property
    def starred(self) -> bool:
        """Whether the keyword has a leading ``*`` (``*fill``, ``*trcl``)."""

    @property
    def value(self) -> str:
        """The value text, exactly as written."""

class GeometryTerm:
    """One term of a cell's geometry expression. ``str(term)`` is its text."""

    @property
    def kind(self) -> str:
        """``"surface"``, ``"complement"``, ``"lparen"``, ``"rparen"`` or
        ``"union"``."""

    @property
    def text(self) -> str:
        """The term's exact text: ``"-1"``, ``"#123"``, ``"("``, ``":"``."""

class Diagnostic:
    """A problem recorded while parsing; the bytes are still preserved."""

    @property
    def severity(self) -> str:
        """``"error"`` or ``"warning"``."""

    @property
    def message(self) -> str:
        """What is wrong."""

    @property
    def start(self) -> int:
        """Byte offset of the problem span: in the source as parsed for
        :attr:`Model.diagnostics`, in the card's text for a card's own."""

    @property
    def end(self) -> int:
        """End byte offset (exclusive) of the problem span."""

class Problem:
    """A dangling reference found by :meth:`Model.validate`. ``str(problem)``
    is its message."""

    @property
    def kind(self) -> str:
        """What is undefined: ``"surface"``, ``"material"``, ``"cell"``,
        ``"universe"``, ``"transform"`` or ``"tally"``."""

    @property
    def id(self) -> int:
        """The undefined id."""

    @property
    def cell(self) -> int | None:
        """The cell that references it, if a cell does (``0``: one with no
        readable id)."""

    @property
    def surface(self) -> int | None:
        """The surface that references it, if a surface does."""

    @property
    def card(self) -> str | None:
        """The name of the data card that references it, if a data card does
        (``"#"`` for a vertical-format row)."""

    @property
    def message(self) -> str:
        """``"cell 2: references undefined surface 9"``."""

class Expr:
    """A cell's geometry as a tree: ``#`` binds tightest, then intersection,
    then union. Parentheses group but leave no node; ``and`` and ``or`` have
    at least two operands. ``str(expr)`` is MCNP geometry text."""

    @property
    def kind(self) -> str:
        """``"surface"``, ``"complement"`` (``#n``), ``"and"``, ``"or"`` or
        ``"not"`` (``#( … )``)."""

    @property
    def operands(self) -> list[Expr]:
        """The operands of ``and`` / ``or``, the region of ``not``; empty
        otherwise."""

    @property
    def surface(self) -> int | None:
        """A surface's signed number (``-1``; a facet counts as its
        macrobody)."""

    @property
    def facet(self) -> int | None:
        """A macrobody facet: ``2`` of ``470.2``."""

    @property
    def cell(self) -> int | None:
        """The cell of a ``#n`` complement."""

class UniverseGraph:
    """The universe structure of a model; see :meth:`Model.universe_graph`."""

    def universes(self) -> list[int]:
        """Every universe that has cells or is filled, ascending; ``0``, the
        top level, included."""

    def cells(self, u: int) -> list[int]:
        """The ids of the cells in universe ``u`` (``0``: the top level), in
        file order."""

    def placements(self, u: int) -> list[Placement]:
        """The cells that fill universe ``u``, in file order. A lattice array
        naming ``u`` with several transforms gives one per transform."""

    def reachable(self) -> list[int]:
        """The universes reachable from the top level through fills,
        ascending, ``0`` included."""

    def unreachable(self) -> list[int]:
        """The universes that have cells but that the top level never
        reaches, ascending."""

    @property
    def unread(self) -> list[tuple[int, str]]:
        """``(cell id, message)`` for cells left out: an unreadable ``U``,
        ``FILL``, ``TRCL`` or ``LAT``, or a missing, unreadable or circular
        ``LIKE`` base."""

    @property
    def data_cards(self) -> list[str]:
        """Names of data cards that may set ``U``, ``FILL``, ``TRCL`` or
        ``LAT``, which the graph does not read (``"#"`` for a vertical-format
        block). Not empty: the graph may be incomplete."""

class Placement:
    """One cell filling a universe."""

    @property
    def cell(self) -> int:
        """The cell whose ``FILL`` names the universe."""

    @property
    def parent(self) -> int:
        """The universe that cell belongs to; ``0`` for the top level."""

    @property
    def lattice(self) -> bool:
        """Whether that cell is a lattice: its fill repeats a number of times
        that depends on geometry."""

    @property
    def transform(self) -> TransformSpec | None:
        """The fill's own transform (``FILL=u (…)``, or the array elements'
        transform)."""

    @property
    def trcl(self) -> TransformSpec | None:
        """The filling cell's ``TRCL``. In the parent's frame the universe
        is placed by ``transform``, then ``trcl``."""

class MergeError(ValueError):
    """Raised by :meth:`Model.merge` on a shared cell/surface/material/transform
    id."""

class ReadError(ValueError):
    """A value on a card is present but cannot be read."""
