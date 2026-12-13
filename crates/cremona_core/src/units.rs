use std::collections::BTreeMap;

use crate::ast::UnitExpr;
use crate::source::Span;

/// A resolved dimension: exponents over SI base units plus a scale factor
/// (stored number × scale = base SI units). Dimension vectors decide
/// compatibility; scales drive conversions.
#[derive(Debug, Clone, PartialEq)]
pub struct Dim {
    /// Base-dimension exponents (`m`, `kg`, `s`, `K`, `mol`, `A`, `cd`).
    pub exps: BTreeMap<String, i32>,
    /// Scale to base SI (`km` → 1000 with `{m: 1}`).
    pub scale: f64,
    /// Affine offset in base SI units (degC/degF only; 0 otherwise).
    /// A value `x` in this unit is `x * scale + offset` in base units.
    /// Composition (`*`/`/`/`^`) drops offsets: only a bare temperature
    /// unit carries one.
    pub offset: f64,
    /// True when the spelling is an SI unit (prefixed SI counts as SI).
    pub si: bool,
    /// Culture/system label for non-SI units (`"Imperial/US"`,
    /// `"Russian"`, ...), `"SI"` for SI units. Drives the I0001 hint.
    pub culture: &'static str,
    /// Original spelling, for diagnostics (`km/h`).
    pub repr: String,
}

impl Dim {
    pub fn dimensionless() -> Self {
        Dim {
            exps: BTreeMap::new(),
            scale: 1.0,
            offset: 0.0,
            si: true,
            culture: "SI",
            repr: "1".to_string(),
        }
    }

    pub fn is_dimensionless(&self) -> bool {
        self.exps.is_empty()
    }

    /// Same physical dimension (scales may differ: `km/h` vs `m/s`).
    pub fn same_dim(&self, other: &Dim) -> bool {
        self.exps == other.exps
    }

    /// Factor converting a number in `self` to `other` (same dimension).
    pub fn to(&self, other: &Dim) -> f64 {
        self.scale / other.scale
    }

    pub fn mul(&self, other: &Dim) -> Dim {
        let mut exps = self.exps.clone();
        for (k, v) in &other.exps {
            let e = exps.get(k).copied().unwrap_or(0).saturating_add(*v);
            if e == 0 {
                exps.remove(k);
            } else {
                exps.insert(k.clone(), e);
            }
        }
        Dim {
            exps,
            scale: self.scale * other.scale,
            offset: 0.0,
            si: self.si && other.si,
            culture: if self.si && other.si {
                "SI"
            } else if !self.si {
                self.culture
            } else {
                other.culture
            },
            repr: format!("{}*{}", self.repr, other.repr),
        }
    }

    pub fn div(&self, other: &Dim) -> Dim {
        let mut exps = self.exps.clone();
        for (k, v) in &other.exps {
            let e = exps.get(k).copied().unwrap_or(0).saturating_sub(*v);
            if e == 0 {
                exps.remove(k);
            } else {
                exps.insert(k.clone(), e);
            }
        }
        Dim {
            exps,
            scale: self.scale / other.scale,
            offset: 0.0,
            si: self.si && other.si,
            culture: if self.si && other.si {
                "SI"
            } else if !self.si {
                self.culture
            } else {
                other.culture
            },
            repr: format!("{}/{}", self.repr, other.repr),
        }
    }

    pub fn pow(&self, n: i32) -> Dim {
        if n == 1 {
            return self.clone();
        }
        let mut exps = BTreeMap::new();
        for (k, v) in &self.exps {
            let e = v.saturating_mul(n);
            if e != 0 {
                exps.insert(k.clone(), e);
            }
        }
        Dim {
            exps,
            scale: self.scale.powi(n),
            offset: 0.0,
            si: self.si,
            culture: self.culture,
            repr: if n == 1 {
                self.repr.clone()
            } else {
                format!("{}^{}", self.repr, n)
            },
        }
    }

    /// Canonical display: `m/s`, `kg*m/s^2`, with a scale prefix when
    /// the spelling was lost (`1000*m`).
    pub fn display(&self) -> String {
        if self.exps.is_empty() {
            return "1".to_string();
        }
        let mut num = vec![];
        let mut den = vec![];
        for (k, v) in &self.exps {
            let part = if v.abs() == 1 {
                k.clone()
            } else {
                format!("{}^{}", k, v.abs())
            };
            if *v > 0 {
                num.push(part);
            } else {
                den.push(part);
            }
        }
        let mut s = num.join("*");
        if !den.is_empty() {
            s.push('/');
            s.push_str(den.join("*").as_str());
        }
        if (self.scale - 1.0).abs() > f64::EPSILON {
            format!("{}*{}", trim_float(self.scale), s)
        } else {
            s
        }
    }
}

fn trim_float(v: f64) -> String {
    format!("{}", v)
}

/// Canonical SI spelling for a dimension, for the I0001 hint.
/// Returns `None` when the dimension has no SI equivalent
/// (currencies, data, count, pixels, dimensionless ratios other
/// than angles) - those uses get no hint.
pub fn si_equivalent(dim: &Dim) -> Option<String> {
    fn eq(dim: &Dim, want: &[(&str, i32)]) -> bool {
        dim.exps.len() == want.len()
            && want
                .iter()
                .all(|(k, v)| dim.exps.get(*k) == Some(v))
    }
    if dim.exps.is_empty() {
        return if dim.culture == "Angle (non-SI)" {
            Some("rad".to_string())
        } else {
            None
        };
    }
    let named = [
        (&[("m", 1)][..], "m"),
        (&[("kg", 1)][..], "kg"),
        (&[("s", 1)][..], "s"),
        (&[("K", 1)][..], "K"),
        (&[("mol", 1)][..], "mol"),
        (&[("A", 1)][..], "A"),
        (&[("cd", 1)][..], "cd"),
        (&[("m", 2)][..], "m^2"),
        (&[("m", 3)][..], "m^3"),
        (&[("s", -1)][..], "Hz"),
        (&[("kg", 1), ("m", 1), ("s", -2)][..], "N"),
        (&[("kg", 1), ("m", -1), ("s", -2)][..], "Pa"),
        (&[("kg", 1), ("m", 2), ("s", -2)][..], "J"),
        (&[("kg", 1), ("m", 2), ("s", -3)][..], "W"),
        (&[("kg", 1), ("m", 2), ("s", -3), ("A", -1)][..], "V"),
        (&[("s", 1), ("A", 1)][..], "C"),
        (&[("m", 1), ("s", -1)][..], "m/s"),
        (&[("m", 1), ("s", -2)][..], "m/s^2"),
        (&[("kg", 1), ("m", 2), ("s", -3), ("A", -2)][..], "ohm"),
        (&[("kg", -1), ("m", -2), ("s", 3), ("A", 2)][..], "S"),
        (&[("kg", 1), ("m", 2), ("s", -2), ("A", -1)][..], "Wb"),
        (&[("kg", 1), ("s", -2), ("A", -1)][..], "T"),
        (&[("kg", 1), ("m", 2), ("s", -2), ("A", -2)][..], "H"),
        (&[("kg", -1), ("m", -2), ("s", 4), ("A", 2)][..], "F"),
    ];
    for (want, name) in named {
        if eq(dim, want) {
            return Some(name.to_string());
        }
    }
    // Generic SI compounds (all exponents over SI base dimensions).
    const SI_BASES: [&str; 7] = ["m", "kg", "s", "K", "mol", "A", "cd"];
    if dim.exps.keys().all(|k| SI_BASES.contains(&k.as_str())) {
        let mut d = dim.clone();
        d.scale = 1.0;
        d.offset = 0.0;
        return Some(d.display());
    }
    None
}

/// One builtin unit: scale to SI + base-dimension exponents + offset
/// (offset nonzero only for degC/degF) + SI classification.
///
/// SI units carry `si: true` and culture `"SI"`; every other unit is
/// classified by the culture/system it belongs to (`"Imperial/US"`,
/// `"Russian"`, `"International accepted"`, ...). Prefixed forms
/// inherit the base unit's classification (`km` is SI, `kmile` is not).
#[derive(Clone)]
struct UnitDef {
    scale: f64,
    exps: BTreeMap<String, i32>,
    offset: f64,
    si: bool,
    culture: &'static str,
}

fn base(
    name: &str,
    scale: f64,
    exps: &[(&str, i32)],
    si: bool,
    culture: &'static str,
) -> (String, UnitDef) {
    let mut m = BTreeMap::new();
    for (k, v) in exps {
        m.insert(k.to_string(), *v);
    }
    (
        name.to_string(),
        UnitDef {
            scale,
            exps: m,
            offset: 0.0,
            si,
            culture,
        },
    )
}

fn base_off(
    name: &str,
    scale: f64,
    exps: &[(&str, i32)],
    offset: f64,
    si: bool,
    culture: &'static str,
) -> (String, UnitDef) {
    let mut m = BTreeMap::new();
    for (k, v) in exps {
        m.insert(k.to_string(), *v);
    }
    (
        name.to_string(),
        UnitDef {
            scale,
            exps: m,
            offset,
            si,
            culture,
        },
    )
}

/// Resolve a unit name: direct hit, else one SI prefix + remainder
/// (`ms` is millisecond: prefix binds tighter than juxtaposition).
fn resolve_name(name: &str) -> Option<UnitDef> {
    let table: Vec<(String, UnitDef)> = vec![
        base("m", 1.0, &[("m", 1)], true, "SI"),
        base("kg", 1.0, &[("kg", 1)], true, "SI"),
        base("s", 1.0, &[("s", 1)], true, "SI"),
        base("K", 1.0, &[("K", 1)], true, "SI"),
        base("mol", 1.0, &[("mol", 1)], true, "SI"),
        base("A", 1.0, &[("A", 1)], true, "SI"),
        base("cd", 1.0, &[("cd", 1)], true, "SI"),
        base("g", 1e-3, &[("kg", 1)], true, "SI"),
        base("Hz", 1.0, &[("s", -1)], true, "SI"),
        base("N", 1.0, &[("kg", 1), ("m", 1), ("s", -2)], true, "SI"),
        base("Pa", 1.0, &[("kg", 1), ("m", -1), ("s", -2)], true, "SI"),
        base("J", 1.0, &[("kg", 1), ("m", 2), ("s", -2)], true, "SI"),
        base("W", 1.0, &[("kg", 1), ("m", 2), ("s", -3)], true, "SI"),
        base("V", 1.0, &[("kg", 1), ("m", 2), ("s", -3), ("A", -1)], true, "SI"),
        base("C", 1.0, &[("s", 1), ("A", 1)], true, "SI"),
        base("eV", 1.602176634e-19, &[("kg", 1), ("m", 2), ("s", -2)], false, "International accepted"),
        base("min", 60.0, &[("s", 1)], false, "International accepted"),
        base("h", 3600.0, &[("s", 1)], false, "International accepted"),
        base("hr", 3600.0, &[("s", 1)], false, "International accepted"),
        base("day", 86400.0, &[("s", 1)], false, "International accepted"),
        base("inch", 0.0254, &[("m", 1)], false, "Imperial/US"),
        base("ft", 0.3048, &[("m", 1)], false, "Imperial/US"),
        base("mile", 1609.344, &[("m", 1)], false, "Imperial/US"),
        base("lb", 0.45359237, &[("kg", 1)], false, "Imperial/US"),
        base("L", 1e-3, &[("m", 3)], false, "International accepted"),
        base("rad", 1.0, &[], true, "SI"),
        // Energy and speed aliases users actually write.
        base("Wh", 3600.0, &[("kg", 1), ("m", 2), ("s", -2)], false, "International accepted"),
        base("mph", 0.44704, &[("m", 1), ("s", -1)], false, "Imperial/US"),
        // Currencies: one base dimension each, so mixing USD with EUR
        // is E0201 (no implicit FX conversion exists to apply).
        base("USD", 1.0, &[("USD", 1)], false, "Currency"),
        base("EUR", 1.0, &[("EUR", 1)], false, "Currency"),
        base("GBP", 1.0, &[("GBP", 1)], false, "Currency"),
        base("JPY", 1.0, &[("JPY", 1)], false, "Currency"),
        base("CHF", 1.0, &[("CHF", 1)], false, "Currency"),
        base("CAD", 1.0, &[("CAD", 1)], false, "Currency"),
        // --- Length (international foot/pound exact definitions) ---
        base("yd", 0.9144, &[("m", 1)], false, "Imperial/US"),
        base("mi", 1609.344, &[("m", 1)], false, "Imperial/US"),
        base("league", 4828.032, &[("m", 1)], false, "Imperial/US"),
        base("nmi", 1852.0, &[("m", 1)], false, "Nautical"),
        base("cable", 185.2, &[("m", 1)], false, "Nautical"),
        base("fathom", 1.8288, &[("m", 1)], false, "Nautical"),
        base("ftm", 1.8288, &[("m", 1)], false, "Nautical"),
        base("chain", 20.1168, &[("m", 1)], false, "Imperial/US"),
        base("furlong", 201.168, &[("m", 1)], false, "Imperial/US"),
        base("rod", 5.0292, &[("m", 1)], false, "Imperial/US"),
        base("perch", 5.0292, &[("m", 1)], false, "Imperial/US"),
        base("pole", 5.0292, &[("m", 1)], false, "Imperial/US"),
        base("link", 0.201168, &[("m", 1)], false, "Imperial/US"),
        base("span", 0.2286, &[("m", 1)], false, "Imperial/US"),
        base("hand", 0.1016, &[("m", 1)], false, "Imperial/US"),
        base("ell", 1.143, &[("m", 1)], false, "Imperial/US"),
        base("angstrom", 1e-10, &[("m", 1)], false, "International accepted"),
        base("micron", 1e-6, &[("m", 1)], false, "International accepted"),
        base("ly", 9.4607304725808e15, &[("m", 1)], false, "Astronomical"),
        base("pc", 3.0856775814913673e16, &[("m", 1)], false, "Astronomical"),
        base("au", 149597870700.0, &[("m", 1)], false, "International accepted"),
        base("point", 0.0254 / 72.0, &[("m", 1)], false, "Typography"),
        base("pica", 0.0254 / 6.0, &[("m", 1)], false, "Typography"),
        base("mil", 2.54e-5, &[("m", 1)], false, "Typography"),
        base("twip", 0.0254 / 1440.0, &[("m", 1)], false, "Typography"),
        // Russian historical (Imperial, post-1899 definitions)
        base("vershok", 0.04445, &[("m", 1)], false, "Russian"),
        base("arshin", 0.7112, &[("m", 1)], false, "Russian"),
        base("sazhen", 2.1336, &[("m", 1)], false, "Russian"),
        base("verst", 1066.8, &[("m", 1)], false, "Russian"),
        // Chinese market units (modern PRC; traditional values differed)
        base("chi", 1.0 / 3.0, &[("m", 1)], false, "Chinese"),
        base("cun", 1.0 / 30.0, &[("m", 1)], false, "Chinese"),
        base("zhang", 10.0 / 3.0, &[("m", 1)], false, "Chinese"),
        base("li", 500.0, &[("m", 1)], false, "Chinese"),
        // Japanese shakkanho (shaku = 10/33 m exactly) and Korean cheok
        base("sun", 1.0 / 33.0, &[("m", 1)], false, "Japanese"),
        base("shaku", 10.0 / 33.0, &[("m", 1)], false, "Japanese"),
        base("cheok", 10.0 / 33.0, &[("m", 1)], false, "Korean"),
        base("jo", 100.0 / 33.0, &[("m", 1)], false, "Japanese"),
        base("ken", 60.0 / 33.0, &[("m", 1)], false, "Japanese"),
        base("cho", 3600.0 / 33.0, &[("m", 1)], false, "Japanese"),
        base("ri", 129600.0 / 33.0, &[("m", 1)], false, "Japanese"),
        // Thai wah
        base("wah", 2.0, &[("m", 1)], false, "Thai"),
        // --- Mass ---
        base("t", 1000.0, &[("kg", 1)], false, "International accepted"),
        base("tonne", 1000.0, &[("kg", 1)], false, "International accepted"),
        base("gr", 6.479891e-5, &[("kg", 1)], false, "Imperial/US"),
        base("dr", 0.0017718451953125, &[("kg", 1)], false, "Imperial/US"),
        base("oz", 0.028349523125, &[("kg", 1)], false, "Imperial/US"),
        base("st", 6.35029318, &[("kg", 1)], false, "Imperial/US"),
        base("slug", 14.5939029372064, &[("kg", 1)], false, "Imperial/US"),
        base("ct", 2e-4, &[("kg", 1)], false, "International accepted"),
        base("dwt", 0.00155517384, &[("kg", 1)], false, "Troy"),
        base("ozt", 0.0311034768, &[("kg", 1)], false, "Troy"),
        base("cwt", 45.359237, &[("kg", 1)], false, "Imperial/US"),
        base("Da", 1.66053906892e-27, &[("kg", 1)], false, "International accepted"),
        // Chinese market + Japanese/Korean + Indian standard (post-1833) + Russian
        base("jin", 0.5, &[("kg", 1)], false, "Chinese"),
        base("catty", 0.5, &[("kg", 1)], false, "Chinese"),
        base("liang", 0.05, &[("kg", 1)], false, "Chinese"),
        base("qian", 0.005, &[("kg", 1)], false, "Chinese"),
        base("dan", 50.0, &[("kg", 1)], false, "Chinese"),
        base("monme", 0.00375, &[("kg", 1)], false, "Japanese"),
        base("don", 0.00375, &[("kg", 1)], false, "Korean"),
        base("kin", 0.6, &[("kg", 1)], false, "Japanese"),
        base("kan", 3.75, &[("kg", 1)], false, "Japanese"),
        base("tola", 0.0116638038, &[("kg", 1)], false, "Indian"),
        base("seer", 0.933104, &[("kg", 1)], false, "Indian"),
        base("maund", 37.324224, &[("kg", 1)], false, "Indian"),
        base("zolotnik", 0.004265754, &[("kg", 1)], false, "Russian"),
        base("funt", 0.40951241, &[("kg", 1)], false, "Russian"),
        base("pood", 16.3804964, &[("kg", 1)], false, "Russian"),
        base("okka", 1.283, &[("kg", 1)], false, "Ottoman"),
        // --- Time ---
        base("d", 86400.0, &[("s", 1)], false, "International accepted"),
        base("sec", 1.0, &[("s", 1)], false, "International accepted"),
        base("hour", 3600.0, &[("s", 1)], false, "International accepted"),
        base("wk", 604800.0, &[("s", 1)], false, "International accepted"),
        base("week", 604800.0, &[("s", 1)], false, "International accepted"),
        base("fortnight", 1209600.0, &[("s", 1)], false, "Imperial/US"),
        base("yr", 31557600.0, &[("s", 1)], false, "International accepted"),
        base("year", 31557600.0, &[("s", 1)], false, "International accepted"),
        base("decade", 315576000.0, &[("s", 1)], false, "International accepted"),
        base("century", 3155760000.0, &[("s", 1)], false, "International accepted"),
        // --- Temperature (degC/degF are affine: offset to kelvin) ---
        base("R", 5.0 / 9.0, &[("K", 1)], false, "Imperial/US"),
        base("degR", 5.0 / 9.0, &[("K", 1)], false, "Imperial/US"),
        base_off("degC", 1.0, &[("K", 1)], 273.15, true, "SI"),
        base_off("celsius", 1.0, &[("K", 1)], 273.15, true, "SI"),
        base_off("degF", 5.0 / 9.0, &[("K", 1)], 273.15 - 32.0 * 5.0 / 9.0, false, "Imperial/US"),
        base_off("fahrenheit", 5.0 / 9.0, &[("K", 1)], 273.15 - 32.0 * 5.0 / 9.0, false, "Imperial/US"),
        // --- Area ---
        base("a", 100.0, &[("m", 2)], false, "International accepted"),
        base("are", 100.0, &[("m", 2)], false, "International accepted"),
        base("ha", 10000.0, &[("m", 2)], false, "International accepted"),
        base("acre", 4046.8564224, &[("m", 2)], false, "Imperial/US"),
        base("tsubo", 400.0 / 121.0, &[("m", 2)], false, "Japanese"),
        base("ping", 400.0 / 121.0, &[("m", 2)], false, "Taiwanese"),
        base("tan", 300.0 * 400.0 / 121.0, &[("m", 2)], false, "Japanese"),
        base("mu", 2000.0 / 3.0, &[("m", 2)], false, "Chinese"),
        base("rai", 1600.0, &[("m", 2)], false, "Thai"),
        base("ngan", 400.0, &[("m", 2)], false, "Thai"),
        base("desyatina", 10925.4, &[("m", 2)], false, "Russian"),
        // --- Volume ---
        base("l", 1e-3, &[("m", 3)], false, "International accepted"),
        base("cc", 1e-6, &[("m", 3)], false, "International accepted"),
        base("gal", 3.785411784e-3, &[("m", 3)], false, "Imperial/US"),
        base("galImp", 4.54609e-3, &[("m", 3)], false, "Imperial (UK)"),
        base("qt", 9.46352946e-4, &[("m", 3)], false, "Imperial/US"),
        base("qtImp", 1.1365225e-3, &[("m", 3)], false, "Imperial (UK)"),
        base("pt", 4.73176473e-4, &[("m", 3)], false, "Imperial/US"),
        base("ptImp", 5.6826125e-4, &[("m", 3)], false, "Imperial (UK)"),
        base("floz", 2.95735295625e-5, &[("m", 3)], false, "Imperial/US"),
        base("flozImp", 2.84130625e-5, &[("m", 3)], false, "Imperial (UK)"),
        base("cup", 2.365882365e-4, &[("m", 3)], false, "Imperial/US"),
        base("tbsp", 1.478676478125e-5, &[("m", 3)], false, "Imperial/US"),
        base("tsp", 4.92892159375e-6, &[("m", 3)], false, "Imperial/US"),
        base("bbl", 0.158987294928, &[("m", 3)], false, "Imperial/US"),
        base("bu", 0.03523907016688, &[("m", 3)], false, "Imperial/US"),
        base("sheng", 1e-3, &[("m", 3)], false, "Chinese"),
        base("dou", 1e-2, &[("m", 3)], false, "Chinese"),
        base("go", 1.8049e-4, &[("m", 3)], false, "Japanese"),
        base("sho", 1.8049e-3, &[("m", 3)], false, "Japanese"),
        base("to", 1.8049e-2, &[("m", 3)], false, "Japanese"),
        base("koku", 0.18049, &[("m", 3)], false, "Japanese"),
        base("vedro", 0.01229941, &[("m", 3)], false, "Russian"),
        base("shtof", 0.001229941, &[("m", 3)], false, "Russian"),
        base("charka", 0.0001229941, &[("m", 3)], false, "Russian"),
        // --- Energy / pressure / force / power / speed / frequency ---
        base("cal", 4.184, &[("kg", 1), ("m", 2), ("s", -2)], false, "International accepted"),
        base("Btu", 1055.05585262, &[("kg", 1), ("m", 2), ("s", -2)], false, "Imperial/US"),
        base("therm", 105505585.262, &[("kg", 1), ("m", 2), ("s", -2)], false, "Imperial/US"),
        base("erg", 1e-7, &[("kg", 1), ("m", 2), ("s", -2)], false, "CGS"),
        base("bar", 1e5, &[("kg", 1), ("m", -1), ("s", -2)], false, "International accepted"),
        base("atm", 101325.0, &[("kg", 1), ("m", -1), ("s", -2)], false, "International accepted"),
        base("torr", 101325.0 / 760.0, &[("kg", 1), ("m", -1), ("s", -2)], false, "International accepted"),
        base("mmHg", 101325.0 / 760.0, &[("kg", 1), ("m", -1), ("s", -2)], false, "International accepted"),
        base("psi", 6894.757293168361, &[("kg", 1), ("m", -1), ("s", -2)], false, "Imperial/US"),
        base("at", 98066.5, &[("kg", 1), ("m", -1), ("s", -2)], false, "International accepted"),
        base("dyn", 1e-5, &[("kg", 1), ("m", 1), ("s", -2)], false, "CGS"),
        base("lbf", 4.4482216152605, &[("kg", 1), ("m", 1), ("s", -2)], false, "Imperial/US"),
        base("kgf", 9.80665, &[("kg", 1), ("m", 1), ("s", -2)], false, "International accepted"),
        base("hp", 745.6998715822702, &[("kg", 1), ("m", 2), ("s", -3)], false, "Imperial/US"),
        base("PS", 735.49875, &[("kg", 1), ("m", 2), ("s", -3)], false, "International accepted"),
        base("rpm", 1.0 / 60.0, &[("s", -1)], false, "International accepted"),
        base("kn", 1852.0 / 3600.0, &[("m", 1), ("s", -1)], false, "Nautical"),
        base("knot", 1852.0 / 3600.0, &[("m", 1), ("s", -1)], false, "Nautical"),
        // --- Electrical derived units ---
        base("ohm", 1.0, &[("kg", 1), ("m", 2), ("s", -3), ("A", -2)], true, "SI"),
        base("S", 1.0, &[("kg", -1), ("m", -2), ("s", 3), ("A", 2)], true, "SI"),
        base("Wb", 1.0, &[("kg", 1), ("m", 2), ("s", -2), ("A", -1)], true, "SI"),
        base("T", 1.0, &[("kg", 1), ("s", -2), ("A", -1)], true, "SI"),
        base("H", 1.0, &[("kg", 1), ("m", 2), ("s", -2), ("A", -2)], true, "SI"),
        base("F", 1.0, &[("kg", -1), ("m", -2), ("s", 4), ("A", 2)], true, "SI"),
        // --- Data (own dimension, like currencies) ---
        base("bit", 1.0, &[("bit", 1)], false, "Data"),
        base("B", 8.0, &[("bit", 1)], false, "Data"),
        base("byte", 8.0, &[("bit", 1)], false, "Data"),
        base("nibble", 4.0, &[("bit", 1)], false, "Data"),
        base("KiB", 8192.0, &[("bit", 1)], false, "Data"),
        base("kibibyte", 8192.0, &[("bit", 1)], false, "Data"),
        base("MiB", 8388608.0, &[("bit", 1)], false, "Data"),
        base("GiB", 1073741824.0, &[("bit", 1)], false, "Data"),
        // --- Angle / dimensionless / count / pixels ---
        base("deg", std::f64::consts::PI / 180.0, &[], false, "Angle (non-SI)"),
        base("degree", std::f64::consts::PI / 180.0, &[], false, "Angle (non-SI)"),
        base("arcmin", std::f64::consts::PI / 10800.0, &[], false, "Angle (non-SI)"),
        base("arcsec", std::f64::consts::PI / 648000.0, &[], false, "Angle (non-SI)"),
        base("rev", 2.0 * std::f64::consts::PI, &[], false, "Angle (non-SI)"),
        base("percent", 0.01, &[], false, "Ratio"),
        base("permille", 0.001, &[], false, "Ratio"),
        base("ppm", 1e-6, &[], false, "Ratio"),
        base("ppb", 1e-9, &[], false, "Ratio"),
        base("count", 1.0, &[("count", 1)], false, "Count"),
        base("dozen", 12.0, &[("count", 1)], false, "Count"),
        base("px", 1.0, &[("px", 1)], false, "Pixel"),
        // --- More currencies (each its own dimension; no implicit FX) ---
        base("CNY", 1.0, &[("CNY", 1)], false, "Currency"),
        base("HKD", 1.0, &[("HKD", 1)], false, "Currency"),
        base("TWD", 1.0, &[("TWD", 1)], false, "Currency"),
        base("KRW", 1.0, &[("KRW", 1)], false, "Currency"),
        base("INR", 1.0, &[("INR", 1)], false, "Currency"),
        base("AUD", 1.0, &[("AUD", 1)], false, "Currency"),
        base("NZD", 1.0, &[("NZD", 1)], false, "Currency"),
        base("SEK", 1.0, &[("SEK", 1)], false, "Currency"),
        base("NOK", 1.0, &[("NOK", 1)], false, "Currency"),
        base("DKK", 1.0, &[("DKK", 1)], false, "Currency"),
        base("PLN", 1.0, &[("PLN", 1)], false, "Currency"),
        base("CZK", 1.0, &[("CZK", 1)], false, "Currency"),
        base("HUF", 1.0, &[("HUF", 1)], false, "Currency"),
        base("BRL", 1.0, &[("BRL", 1)], false, "Currency"),
        base("MXN", 1.0, &[("MXN", 1)], false, "Currency"),
        base("ZAR", 1.0, &[("ZAR", 1)], false, "Currency"),
        base("AED", 1.0, &[("AED", 1)], false, "Currency"),
        base("SGD", 1.0, &[("SGD", 1)], false, "Currency"),
        base("THB", 1.0, &[("THB", 1)], false, "Currency"),
        base("IDR", 1.0, &[("IDR", 1)], false, "Currency"),
        base("PHP", 1.0, &[("PHP", 1)], false, "Currency"),
        base("MYR", 1.0, &[("MYR", 1)], false, "Currency"),
        base("VND", 1.0, &[("VND", 1)], false, "Currency"),
        base("TRY", 1.0, &[("TRY", 1)], false, "Currency"),
        base("RUB", 1.0, &[("RUB", 1)], false, "Currency"),
        base("UAH", 1.0, &[("UAH", 1)], false, "Currency"),
        base("ILS", 1.0, &[("ILS", 1)], false, "Currency"),
        base("SAR", 1.0, &[("SAR", 1)], false, "Currency"),
        base("QAR", 1.0, &[("QAR", 1)], false, "Currency"),
        base("KWD", 1.0, &[("KWD", 1)], false, "Currency"),
        base("PKR", 1.0, &[("PKR", 1)], false, "Currency"),
        base("BDT", 1.0, &[("BDT", 1)], false, "Currency"),
        base("LKR", 1.0, &[("LKR", 1)], false, "Currency"),
        base("EGP", 1.0, &[("EGP", 1)], false, "Currency"),
        base("NGN", 1.0, &[("NGN", 1)], false, "Currency"),
        base("KES", 1.0, &[("KES", 1)], false, "Currency"),
        base("CLP", 1.0, &[("CLP", 1)], false, "Currency"),
        base("COP", 1.0, &[("COP", 1)], false, "Currency"),
        base("PEN", 1.0, &[("PEN", 1)], false, "Currency"),
        base("ARS", 1.0, &[("ARS", 1)], false, "Currency"),
        base("UYU", 1.0, &[("UYU", 1)], false, "Currency"),
        base("ISK", 1.0, &[("ISK", 1)], false, "Currency"),
        base("RON", 1.0, &[("RON", 1)], false, "Currency"),
        base("RSD", 1.0, &[("RSD", 1)], false, "Currency"),
    ];
    for (n, v) in &table {
        if n == name {
            return Some(v.clone());
        }
    }
    // SI prefixes (case-sensitive): k M G m u n p c d h.
    // A prefixed affine unit (e.g. mdegC) drops its offset and reads as
    // a temperature difference.
    let prefixes: &[(&str, f64)] = &[
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("m", 1e-3),
        ("u", 1e-6),
        ("n", 1e-9),
        ("p", 1e-12),
        ("c", 1e-2),
        ("d", 1e-1),
        ("h", 1e2),
    ];
    for (pre, ps) in prefixes {
        if let Some(rest) = name.strip_prefix(pre) {
            if rest.is_empty() {
                continue;
            }
            // The remainder must itself resolve (one level).
            for (n, def) in &table {
                if n == rest {
                    return Some(UnitDef {
                        scale: *ps * def.scale,
                        exps: def.exps.clone(),
                        offset: 0.0,
                        si: def.si,
                        culture: def.culture,
                    });
                }
            }
        }
    }
    None
}

/// Evaluate a parsed unit expression into a `Dim`.
/// Unknown names report the span for E0401.
pub fn eval(expr: &UnitExpr) -> Result<Dim, (Span, String)> {
    match expr {
        UnitExpr::Name(n, sp) => match resolve_name(n) {
            Some(def) => Ok(Dim {
                exps: def.exps,
                scale: def.scale,
                offset: def.offset,
                si: def.si,
                culture: def.culture,
                repr: n.clone(),
            }),
            None => Err((*sp, format!("unknown unit `{}`", n))),
        },
        UnitExpr::Mul(a, b) => {
            let x = eval(a)?;
            let y = eval(b)?;
            Ok(x.mul(&y))
        }
        UnitExpr::Div(a, b) => {
            let x = eval(a)?;
            let y = eval(b)?;
            Ok(x.div(&y))
        }
        UnitExpr::Pow(a, n) => {
            let x = eval(a)?;
            Ok(x.pow(*n))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centi_prefix_resolves() {
        let def = resolve_name("cm").expect("cm resolves");
        assert_eq!(def.scale, 0.01);
        assert_eq!(def.exps.get("m"), Some(&1));
        assert_eq!(def.offset, 0.0);
        assert!(def.si);
    }

    #[test]
    fn affine_temperatures_carry_offsets() {
        let c = resolve_name("degC").expect("degC resolves");
        assert_eq!((c.scale, c.offset), (1.0, 273.15));
        assert_eq!(c.exps.get("K"), Some(&1));
        assert!(c.si);
        let f = resolve_name("degF").expect("degF resolves");
        assert!((f.scale - 5.0 / 9.0).abs() < 1e-15);
        assert!((f.offset - (273.15 - 32.0 * 5.0 / 9.0)).abs() < 1e-12);
        assert!(!f.si);
        // 100 degC == 212 degF through scale+offset.
        let kelvin = 100.0 * c.scale + c.offset;
        let back = (kelvin - f.offset) / f.scale;
        assert!((back - 212.0).abs() < 1e-9, "got {back}");
    }

    #[test]
    fn prefixed_and_cultural_units_resolve() {
        // kB = k + B (byte = 8 bit)
        let kb = resolve_name("kB").expect("kB resolves");
        assert_eq!(kb.scale, 8000.0);
        assert_eq!(kb.exps.get("bit"), Some(&1));
        assert!(!kb.si);
        // tonne vs tesla are case-distinct
        assert_eq!(resolve_name("t").unwrap().scale, 1000.0);
        assert_eq!(resolve_name("T").unwrap().exps.get("A"), Some(&-1));
        assert!(resolve_name("T").unwrap().si);
        // cultural units
        assert!((resolve_name("shaku").unwrap().scale - 10.0 / 33.0).abs() < 1e-15);
        assert_eq!(resolve_name("jin").unwrap().culture, "Chinese");
        assert_eq!(resolve_name("tola").unwrap().culture, "Indian");
        assert_eq!(resolve_name("tola").unwrap().scale, 0.0116638038);
        assert_eq!(resolve_name("tsubo").unwrap().exps.get("m"), Some(&2));
        assert_eq!(resolve_name("px").unwrap().exps.get("px"), Some(&1));
        assert_eq!(resolve_name("percent").unwrap().scale, 0.01);
        assert_eq!(resolve_name("yd").unwrap().culture, "Imperial/US");
        assert!(resolve_name("km").unwrap().si);
    }

    #[test]
    fn si_equivalents() {
        let ev = |name: &str| {
            let def = resolve_name(name).unwrap();
            si_equivalent(&Dim {
                exps: def.exps,
                scale: def.scale,
                offset: def.offset,
                si: def.si,
                culture: def.culture,
                repr: name.to_string(),
            })
        };
        assert_eq!(ev("yd").as_deref(), Some("m"));
        assert_eq!(ev("acre").as_deref(), Some("m^2"));
        assert_eq!(ev("gal").as_deref(), Some("m^3"));
        assert_eq!(ev("cal").as_deref(), Some("J"));
        assert_eq!(ev("psi").as_deref(), Some("Pa"));
        assert_eq!(ev("deg").as_deref(), Some("rad"));
        assert_eq!(ev("USD"), None);
        assert_eq!(ev("byte"), None);
        assert_eq!(ev("percent"), None);
    }

    #[test]
    fn unknown_names_stay_unknown() {
        assert!(resolve_name("furlongs").is_none());
        assert!(resolve_name("cm2").is_none());
        assert!(resolve_name("Btu2").is_none());
    }
}
