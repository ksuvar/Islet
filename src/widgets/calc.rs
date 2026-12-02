//! Calculator widget: a one-line field, the answer updates while typing. Supports + - * / ^ ( ), `x`/`×`/`÷`,
//! percentages (`200 + 10%` = 220, `15% of 80` = 12, `50%` = 0.5), `sqrt( )`, `pi`, and unit conversions
//! (`5 km in mi`, `100 f to c`, `2 gib in mb`).

use super::Widget;
use crate::app::Ctx;
use crate::gfx::controls::{Change, TextInput};
use crate::gfx::{Canvas, Font, Rect};
use crate::island::tabs::{Key, Pointer, PointerKind};

// ---- evaluation ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Op(char),
    Open,
    Close,
    Pct,
    Of,
    Sqrt,
}

fn lex(s: &str) -> Option<Vec<Tok>> {
    let mut out = Vec::new();
    let cs: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            ' ' | '\t' | ',' | '_' => i += 1,
            '0'..='9' | '.' => {
                let st = i;
                // A comma between digits is a decimal comma ("2,5"), as typed in many languages.
                let num = |j: usize| cs[j].is_ascii_digit() || cs[j] == '.' || (cs[j] == ',' && j + 1 < cs.len() && cs[j + 1].is_ascii_digit());
                while i < cs.len() && num(i) {
                    i += 1;
                }
                // Exponent: 1e3, 2.5E-4.
                if i + 1 < cs.len() && (cs[i] == 'e' || cs[i] == 'E') && (cs[i + 1].is_ascii_digit() || (cs[i + 1] == '-' && i + 2 < cs.len() && cs[i + 2].is_ascii_digit())) {
                    i += 2;
                    while i < cs.len() && cs[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                out.push(Tok::Num(cs[st..i].iter().map(|&c| if c == ',' { '.' } else { c }).collect::<String>().parse().ok()?));
            }
            '+' | '-' | '*' | '/' | '^' => {
                out.push(Tok::Op(c));
                i += 1;
            }
            '×' | 'x' | 'X' => {
                out.push(Tok::Op('*'));
                i += 1;
            }
            '÷' | ':' => {
                out.push(Tok::Op('/'));
                i += 1;
            }
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            '%' => {
                out.push(Tok::Pct);
                i += 1;
            }
            _ if c.is_alphabetic() => {
                let st = i;
                while i < cs.len() && cs[i].is_alphabetic() {
                    i += 1;
                }
                let w: String = cs[st..i].iter().collect::<String>().to_lowercase();
                out.push(match w.as_str() {
                    "of" => Tok::Of,
                    "sqrt" | "kök" => Tok::Sqrt,
                    "pi" | "π" => Tok::Num(std::f64::consts::PI),
                    "e" => Tok::Num(std::f64::consts::E),
                    "mod" => Tok::Op('%'),
                    _ => return None,
                });
            }
            'π' => {
                out.push(Tok::Num(std::f64::consts::PI));
                i += 1;
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A value and whether it is a bare percentage (`10%`), which `+`/`-` apply relative to the left side.
#[derive(Clone, Copy)]
struct V(f64, bool);

struct P {
    t: Vec<Tok>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<Tok> {
        self.t.get(self.i).copied()
    }
    fn eat(&mut self, t: Tok) -> bool {
        let ok = self.peek() == Some(t);
        if ok {
            self.i += 1;
        }
        ok
    }
    fn expr(&mut self) -> Option<V> {
        let mut a = self.term()?.0;
        loop {
            let op = match self.peek() {
                Some(Tok::Op(o @ ('+' | '-'))) => o,
                _ => return Some(V(a, false)),
            };
            self.i += 1;
            let V(b, pct) = self.term()?;
            let b = if pct { a * b } else { b };
            a = if op == '+' { a + b } else { a - b };
        }
    }
    fn term(&mut self) -> Option<V> {
        let mut v = self.unary()?;
        loop {
            match self.peek() {
                Some(Tok::Op(o @ ('*' | '/' | '%'))) => {
                    self.i += 1;
                    let b = self.unary()?.0;
                    v = V(
                        match o {
                            '*' => v.0 * b,
                            '/' if b != 0.0 => v.0 / b,
                            '%' if b != 0.0 => v.0.rem_euclid(b),
                            _ => return None,
                        },
                        false,
                    );
                }
                Some(Tok::Of) => {
                    self.i += 1;
                    let b = self.unary()?.0;
                    v = V(v.0 * b, false);
                }
                _ => return Some(v),
            }
        }
    }
    fn unary(&mut self) -> Option<V> {
        if self.eat(Tok::Op('-')) {
            let V(x, p) = self.unary()?;
            return Some(V(-x, p));
        }
        if self.eat(Tok::Op('+')) {
            return self.unary();
        }
        self.power()
    }
    fn power(&mut self) -> Option<V> {
        let base = self.postfix()?;
        if self.eat(Tok::Op('^')) {
            let e = self.unary()?.0;
            return Some(V(base.0.powf(e), false));
        }
        Some(base)
    }
    fn postfix(&mut self) -> Option<V> {
        let x = self.primary()?;
        if self.eat(Tok::Pct) {
            return Some(V(x / 100.0, true));
        }
        Some(V(x, false))
    }
    fn primary(&mut self) -> Option<f64> {
        match self.peek()? {
            Tok::Num(n) => {
                self.i += 1;
                Some(n)
            }
            Tok::Open => {
                self.i += 1;
                let v = self.expr()?.0;
                self.eat(Tok::Close); // a missing ")" at the end is forgiven while typing
                Some(v)
            }
            Tok::Sqrt => {
                self.i += 1;
                let v = self.primary()?;
                (v >= 0.0).then(|| v.sqrt())
            }
            _ => None,
        }
    }
}

/// Evaluates an arithmetic expression.
pub fn eval(s: &str) -> Option<f64> {
    let mut p = P { t: lex(s)?, i: 0 };
    let v = p.expr()?.0;
    (p.i == p.t.len() && v.is_finite()).then_some(v)
}

/// (aliases, dimension, factor to the base unit). Temperatures are special-cased.
const UNITS: &[(&[&str], &str, f64)] = &[
    (&["m", "meter", "meters", "metre", "metres", "metre"], "len", 1.0),
    (&["km", "kilometer", "kilometers", "kilometre", "kilometres"], "len", 1000.0),
    (&["cm"], "len", 0.01),
    (&["mm"], "len", 0.001),
    (&["mi", "mile", "miles"], "len", 1609.344),
    (&["ft", "foot", "feet"], "len", 0.3048),
    (&["inch", "inches"], "len", 0.0254),
    (&["yd", "yard", "yards"], "len", 0.9144),
    (&["nmi"], "len", 1852.0),
    (&["kg", "kilo", "kilos"], "mass", 1.0),
    (&["g", "gram", "grams"], "mass", 0.001),
    (&["mg"], "mass", 1e-6),
    (&["t", "tonne", "tonnes", "ton"], "mass", 1000.0),
    (&["lb", "lbs", "pound", "pounds"], "mass", 0.45359237),
    (&["oz", "ounce", "ounces"], "mass", 0.028349523125),
    (&["st", "stone"], "mass", 6.35029318),
    (&["l", "liter", "liters", "litre", "litres", "lt"], "vol", 1.0),
    (&["ml"], "vol", 0.001),
    (&["gal", "gallon", "gallons"], "vol", 3.785411784),
    (&["cup", "cups"], "vol", 0.2365882365),
    (&["floz"], "vol", 0.0295735295625),
    (&["kmh", "km/h", "kph"], "speed", 1.0 / 3.6),
    (&["mph"], "speed", 0.44704),
    (&["m/s", "mps"], "speed", 1.0),
    (&["kn", "knot", "knots"], "speed", 0.514444),
    (&["s", "sec", "secs", "second", "seconds", "sn"], "time", 1.0),
    (&["min", "mins", "minute", "minutes", "dk"], "time", 60.0),
    (&["h", "hr", "hrs", "hour", "hours", "sa", "saat"], "time", 3600.0),
    (&["d", "day", "days", "gün"], "time", 86400.0),
    (&["wk", "week", "weeks", "hafta"], "time", 604800.0),
    (&["b", "byte", "bytes"], "data", 1.0),
    (&["kb"], "data", 1e3),
    (&["mb"], "data", 1e6),
    (&["gb"], "data", 1e9),
    (&["tb"], "data", 1e12),
    (&["kib"], "data", 1024.0),
    (&["mib"], "data", 1048576.0),
    (&["gib"], "data", 1073741824.0),
    (&["tib"], "data", 1099511627776.0),
    (&["bit", "bits"], "data", 0.125),
    (&["kbit", "kbps"], "data", 125.0),
    (&["mbit", "mbps"], "data", 125_000.0),
    (&["gbit", "gbps"], "data", 125_000_000.0),
    (&["m2", "sqm"], "area", 1.0),
    (&["km2"], "area", 1e6),
    (&["ha", "hectare", "hectares"], "area", 1e4),
    (&["acre", "acres"], "area", 4046.8564224),
    (&["ft2", "sqft"], "area", 0.09290304),
    (&["c", "°c", "celsius"], "temp", 0.0),
    (&["f", "°f", "fahrenheit"], "temp", 0.0),
    (&["k", "kelvin"], "temp", 0.0),
];

fn unit(name: &str) -> Option<(&'static str, &'static str, f64)> {
    let n = name.trim().to_lowercase();
    UNITS.iter().find(|(a, _, _)| a.contains(&n.as_str())).map(|(a, d, f)| (a[0], *d, *f))
}

fn to_kelvin(u: &str, v: f64) -> f64 {
    match u {
        "c" => v + 273.15,
        "f" => (v - 32.0) * 5.0 / 9.0 + 273.15,
        _ => v,
    }
}

fn from_kelvin(u: &str, k: f64) -> f64 {
    match u {
        "c" => k - 273.15,
        "f" => (k - 273.15) * 9.0 / 5.0 + 32.0,
        _ => k,
    }
}

/// `<expression> <unit> in|to|-> <unit>` -> (value, target unit name).
pub fn convert(s: &str) -> Option<(f64, &'static str)> {
    let low = s.to_lowercase();
    let (lhs, rhs) = [" in ", " to ", "->", " = ", " into "].iter().find_map(|sep| low.rsplit_once(sep))?;
    let to = unit(rhs)?;
    // The unit is the trailing run of non-numeric characters on the left.
    let lhs = lhs.trim();
    let split = lhs.rfind(|c: char| c.is_ascii_digit() || c == ')' || c == '.').map(|i| i + 1)?;
    let from = unit(&lhs[split..])?;
    let v = eval(&lhs[..split])?;
    if from.1 != to.1 {
        return None;
    }
    let out = if from.1 == "temp" { from_kelvin(to.0, to_kelvin(from.0, v)) } else { v * from.2 / to.2 };
    Some((out, to.0))
}

/// Up to 10 significant digits, no trailing zeros; thousands kept plain.
pub fn fmt(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let mag = v.abs().log10().floor() as i32;
    if !(-6..15).contains(&mag) {
        return format!("{v:.4e}");
    }
    let decimals = (9 - mag).clamp(0, 12) as usize;
    let s = format!("{v:.decimals$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

/// What the widget shows for `input`: the answer, or None while it does not make sense yet.
pub fn answer(input: &str) -> Option<String> {
    if input.trim().is_empty() {
        return None;
    }
    if let Some((v, u)) = convert(input) {
        let u = if u.len() == 1 && "cfk".contains(u) { format!("°{}", u.to_uppercase()) } else { u.to_string() };
        return Some(format!("{} {u}", fmt(v)));
    }
    eval(input).map(fmt)
}

// ---- widget -------------------------------------------------------------------------------------------

pub struct Calculator {
    field: TextInput,
}

impl Default for Calculator {
    fn default() -> Self {
        Self { field: TextInput::new(crate::i18n::t("w.calculator.name"), "") }
    }
}

impl Widget for Calculator {
    fn id(&self) -> &'static str {
        "calculator"
    }
    fn name(&self) -> &'static str {
        "w.calculator.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        self.field.placeholder = crate::i18n::t("w.calculator.hint").into();
        let res = answer(&self.field.text);
        let big = res.clone().unwrap_or_else(|| if self.field.text.is_empty() { "0".into() } else { "…".into() });
        c.icon('\u{E8EF}', Rect::new(r.x + 12.0, r.y + 10.0, 18.0, 18.0), 14.0, p.fg2.alpha(a));
        c.text(&big, Rect::new(r.x + 12.0, r.y + 30.0, r.w - 24.0, 34.0), Font::display(26.0).right(), p.fg.alpha(a));
        self.field.draw(c, Rect::new(r.x + 10.0, r.b() - 40.0, r.w - 20.0, 30.0), a);
    }
    fn pointer(&mut self, _ctx: &mut Ctx, p: Pointer) -> bool {
        self.field.pointer(p).redraw() || p.kind == PointerKind::Down
    }
    fn key(&mut self, _ctx: &mut Ctx, k: Key) -> bool {
        match self.field.key(k) {
            Change::Commit(_) => {
                // Enter keeps the answer in the field so it can be used for the next step.
                if let Some(v) = answer(&self.field.text).filter(|_| convert(&self.field.text).is_none()) {
                    self.field = TextInput::new(crate::i18n::t("w.calculator.name"), v);
                    self.field.focused = true;
                }
                true
            }
            c => c.redraw(),
        }
    }
    fn caret(&self) -> Option<Rect> {
        self.field.focused.then(|| self.field.caret_rect())
    }
    fn blur(&mut self, _ctx: &mut Ctx) {
        self.field.focused = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Option<f64>, b: f64) {
        let a = a.unwrap_or(f64::NAN);
        assert!((a - b).abs() < 1e-6 * b.abs().max(1.0), "{a} != {b}");
    }

    #[test]
    fn arithmetic() {
        close(eval("2+3*4"), 14.0);
        close(eval("(2+3)*4"), 20.0);
        close(eval("2^10"), 1024.0);
        close(eval("-3^2"), -9.0);
        close(eval("10/4"), 2.5);
        close(eval("7 x 6"), 42.0);
        close(eval("2,5 * 2"), 5.0);
        close(eval("sqrt 16 + 1"), 5.0);
        close(eval("2 * (3 + 4"), 14.0);
        close(eval("1e3 / 2"), 500.0);
        assert_eq!(eval("1/0"), None);
        assert_eq!(eval("2 +"), None);
        assert_eq!(eval("hello"), None);
    }

    #[test]
    fn percentages() {
        close(eval("200 + 10%"), 220.0);
        close(eval("200 - 10%"), 180.0);
        close(eval("15% of 80"), 12.0);
        close(eval("50%"), 0.5);
        close(eval("80 * 15%"), 12.0);
        close(eval("(100 + 20%) * 2"), 240.0);
    }

    #[test]
    fn conversions() {
        let c = |s: &str| convert(s).map(|(v, _)| v);
        close(c("5 km in mi"), 3.106855961);
        close(c("100 f to c"), 37.777777778);
        close(c("0 c to f"), 32.0);
        close(c("1 gib in mb"), 1073.741824);
        close(c("100 mbps to mb"), 12.5);
        close(c("2*3 kg to lb"), 13.227735731);
        close(c("90 min in h"), 1.5);
        assert_eq!(convert("5 km in kg"), None);
        assert_eq!(answer("100 f to c").as_deref(), Some("37.77777778 °C"));
        assert_eq!(answer("0.1+0.2").as_deref(), Some("0.3"));
        assert_eq!(answer("10/3").as_deref(), Some("3.333333333"));
        assert_eq!(answer(""), None);
    }
}
