//! Typed projection of a surface card: `[*|+]id [transform] mnemonic coeffs...`

use migjorn_syntax::{Card, SyntaxKind};
use std::ops::Range;

use crate::diagnostic::ReadError;
use crate::scan::{float_at, int_at, kind_at, next, sig, text_at};
use crate::values::Values;

#[derive(Debug, Clone)]
pub(crate) struct SurfaceLayout {
    pub id: Option<i64>,
    pub id_tok: Option<usize>,
    /// Leading `*`: a reflective boundary.
    pub reflective: bool,
    /// Token index of the leading `*`, when present.
    pub star_tok: Option<usize>,
    /// Leading `+`: a white boundary. The `+` lives inside the id token, so
    /// renumbering must rewrite the token including its prefix.
    pub white: bool,
    /// Optional transform number before the mnemonic. Negative means periodic,
    /// and the sign must survive a renumber.
    pub transform: Option<i64>,
    pub transform_tok: Option<usize>,
    pub mnemonic_tok: Option<usize>,
    /// Token index of the first coefficient.
    pub coeffs_start: usize,
    pub well_formed: bool,
}

pub(crate) fn layout(card: &Card) -> SurfaceLayout {
    let end = card.tokens().len();
    let mut out = SurfaceLayout {
        id: None,
        id_tok: None,
        reflective: false,
        star_tok: None,
        white: false,
        transform: None,
        transform_tok: None,
        mnemonic_tok: None,
        coeffs_start: end,
        well_formed: false,
    };

    let Some(mut i) = sig(card, 0) else {
        return out;
    };
    if kind_at(card, i) == Some(SyntaxKind::Star) {
        out.reflective = true;
        out.star_tok = Some(i);
        match next(card, i) {
            Some(j) => i = j,
            None => return out,
        }
    }

    out.white = text_at(card, i).is_some_and(|t| t.starts_with('+'));
    out.id = int_at(card, i).filter(|&id| id > 0);
    out.id_tok = Some(i);

    let Some(j) = next(card, i) else {
        return out;
    };

    // A number here is a transform only if a mnemonic follows it; otherwise the
    // card is malformed and we would swallow the mnemonic slot.
    let mnemonic = if kind_at(card, j) == Some(SyntaxKind::Number) {
        match next(card, j).filter(|&k| kind_at(card, k) == Some(SyntaxKind::Ident)) {
            Some(k) => {
                out.transform = int_at(card, j);
                out.transform_tok = Some(j);
                Some(k)
            }
            None => None,
        }
    } else if kind_at(card, j) == Some(SyntaxKind::Ident) {
        Some(j)
    } else {
        None
    };

    out.mnemonic_tok = mnemonic;
    out.coeffs_start = mnemonic.and_then(|k| next(card, k)).unwrap_or(end);
    out.well_formed = out.id.is_some() && mnemonic.is_some() && out.coeffs_start < end;
    out
}

/// The surface's mnemonic, uppercased for comparison but returned as written.
pub(crate) fn mnemonic<'a>(card: &'a Card, l: &SurfaceLayout) -> Option<&'a str> {
    l.mnemonic_tok.and_then(|i| text_at(card, i))
}

/// Token indices of the surface's coefficients, in file order, when every
/// one is a plain number; `None` when a shortcut (`2R`, `1I`, ...) stands for
/// several, so a coefficient has no token of its own to edit.
pub(crate) fn coeff_tokens(card: &Card, l: &SurfaceLayout) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    let mut i = l.coeffs_start;
    let end = card.tokens().len();
    while let Some(k) = sig(card, i).filter(|&k| k < end) {
        float_at(card, k)?;
        out.push(k);
        i = k + 1;
    }
    Some(out)
}

/// The coefficient values, shortcuts expanded the way MCNP reads them on a
/// surface card (a `J` is 0).
pub(crate) fn coeffs(card: &Card, l: &SurfaceLayout) -> Result<Vec<f64>, ReadError> {
    let end = card.tokens().len();
    // The common case, every coefficient a plain number, in one pass.
    let mut out = Vec::new();
    let mut i = l.coeffs_start;
    while let Some(k) = sig(card, i).filter(|&k| k < end) {
        match float_at(card, k) {
            Some(v) => out.push(v),
            None => {
                let values = Values::new(card, l.coeffs_start, end);
                return Ok(values
                    .expand()?
                    .into_iter()
                    .map(|v| v.unwrap_or(0.0))
                    .collect());
            }
        }
        i = k + 1;
    }
    Ok(out)
}

/// The first coefficient that cannot be read, or a coefficient count MCNP
/// rejects for the mnemonic, as a token range and a message.
pub(crate) fn coeff_problem(card: &Card, l: &SurfaceLayout) -> Option<(Range<usize>, String)> {
    let end = card.tokens().len();
    let mut i = l.coeffs_start;
    let mut count = 0;
    while let Some(k) = sig(card, i).filter(|&k| k < end) {
        if float_at(card, k).is_none() {
            return match coeffs(card, l) {
                Err(e) => Some((token_range(card, &e.span), e.message)),
                Ok(values) => arity_problem(mnemonic(card, l)?, values.len())
                    .map(|message| (l.coeffs_start..end, message)),
            };
        }
        count += 1;
        i = k + 1;
    }
    arity_problem(mnemonic(card, l)?, count).map(|message| (l.coeffs_start..end, message))
}

/// The coefficient counts MCNP accepts for a surface mnemonic, as
/// `(accepted counts, at least)`: `P` takes any count from 4 on. `None` for a
/// mnemonic not listed, which is not checked. Measured on MCNP 6.2: any other
/// count is "number of entries is incorrect" (`docs/03-mcnp-reference.md`,
/// "Surface coefficient counts").
fn arity(mnemonic: &str) -> Option<(&'static [usize], bool)> {
    // Every checked mnemonic is 1 to 3 bytes: lowercase it on the stack, as
    // this runs for every surface at parse.
    let bytes = mnemonic.as_bytes();
    if bytes.is_empty() || bytes.len() > 3 {
        return None;
    }
    let mut buf = [0u8; 3];
    for (b, c) in buf.iter_mut().zip(bytes) {
        *b = c.to_ascii_lowercase();
    }
    Some(match std::str::from_utf8(&buf[..bytes.len()]).ok()? {
        "p" => (&[4], true),
        "px" | "py" | "pz" | "so" | "cx" | "cy" | "cz" => (&[1], false),
        "sx" | "sy" | "sz" => (&[2], false),
        "c/x" | "c/y" | "c/z" => (&[3], false),
        "s" => (&[4], false),
        "kx" | "ky" | "kz" => (&[2, 3], false),
        "k/x" | "k/y" | "k/z" => (&[4, 5], false),
        "tx" | "ty" | "tz" | "rpp" => (&[6], false),
        "x" | "y" | "z" => (&[2, 4, 6], false),
        "sq" | "gq" => (&[10], false),
        "sph" => (&[1, 4], false),
        "rcc" | "ell" => (&[7], false),
        "trc" => (&[8], false),
        "box" => (&[9, 12], false),
        "rec" => (&[10, 12], false),
        "rhp" | "hex" => (&[7, 8, 9, 10, 11, 12, 13, 14, 15], false),
        "wed" => (&[12], false),
        "arb" => (&[30], false),
        _ => return None,
    })
}

/// Why `count` coefficients are not accepted for `mnemonic`, or `None` when
/// they are (or the mnemonic is not checked).
pub(crate) fn arity_problem(mnemonic: &str, count: usize) -> Option<String> {
    let (counts, at_least) = arity(mnemonic)?;
    let ok = if at_least {
        count >= counts[0]
    } else {
        counts.contains(&count)
    };
    if ok {
        return None;
    }
    let expected = if at_least {
        format!("at least {}", counts[0])
    } else if counts.len() > 2 && counts.windows(2).all(|w| w[1] == w[0] + 1) {
        format!("{} to {}", counts[0], counts[counts.len() - 1])
    } else {
        let mut s = String::new();
        for (k, c) in counts.iter().enumerate() {
            if k > 0 {
                s.push_str(if k + 1 == counts.len() { " or " } else { ", " });
            }
            s.push_str(&c.to_string());
        }
        s
    };
    let noun = if counts == [1] && !at_least {
        "coefficient"
    } else {
        "coefficients"
    };
    Some(format!(
        "{} takes {expected} {noun}, not {count}",
        mnemonic.to_ascii_uppercase()
    ))
}

/// The tokens covering byte range `span` of the card.
pub(crate) fn token_range(card: &Card, span: &Range<usize>) -> Range<usize> {
    let toks = card.tokens();
    let start = toks
        .iter()
        .position(|t| t.end() as usize > span.start)
        .unwrap_or(toks.len());
    let end = toks
        .iter()
        .rposition(|t| (t.start as usize) < span.end)
        .map_or(start, |i| i + 1);
    start..end.max(start)
}
