//! The configuration Islet sends (pure; no Windows calls).
//!
//! Message: `{"detach": bool, "panels": ["notification_center", ...], "vars": {"surface": "#FF000000", ...},
//! "selectors": <styler/selectors.json>}`. Selectors file:
//! `{"version": 1, "values": {name: Spec | {material: Spec}}, "rules": [{"id", "panel", "match", "under"?, "set"}]}`
//! - `match` / `under`: `"Type#Name"`, `"Type"` or `"#Name"`; a type without a dot matches the last segment of
//!   the full type name. `under` must match some ancestor.
//! - `set`: property name -> `"$value"` (a named value) or a Spec.
//! - Spec: `{"type": "Windows.UI.Xaml.Media.SolidColorBrush", "value": "{surface}", "props": {name: Spec}}`:
//!   an instance created from `value` (XAML attribute syntax), then `props` set on it. `{var}` takes a var.
//!   A named value without `type` is keyed by the `material` var (`solid` / `acrylic`).

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct Sel {
    ty: Option<String>,
    name: Option<String>,
}

impl Sel {
    pub fn parse(s: &str) -> Option<Sel> {
        let (ty, name) = s.split_once('#').unwrap_or((s, ""));
        let part = |x: &str| (!x.trim().is_empty()).then(|| x.trim().to_string());
        let sel = Sel { ty: part(ty), name: part(name) };
        (sel.ty.is_some() || sel.name.is_some()).then_some(sel)
    }

    pub fn hit(&self, ty: &str, name: &str) -> bool {
        self.name.as_deref().is_none_or(|n| n == name)
            && self.ty.as_deref().is_none_or(|t| t == ty || (!t.contains('.') && ty.rsplit('.').next() == Some(t)))
    }
}

/// A value to create in the shell: `CreateInstance(ty, value)`, then each prop set on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Spec {
    pub ty: String,
    pub value: String,
    pub props: Vec<(String, Spec)>,
}

#[derive(Debug)]
pub struct Rule {
    pub id: String,
    pub sel: Sel,
    pub under: Option<Sel>,
    pub set: Vec<(String, Spec)>,
}

#[derive(Debug, Default)]
pub struct Config {
    pub detach: bool,
    /// Rules of enabled panels only, values resolved.
    pub rules: Vec<Rule>,
    /// Rules or values that could not be used (reported back to Islet's log).
    pub errors: Vec<String>,
}

#[derive(Deserialize)]
struct Msg {
    #[serde(default)]
    detach: bool,
    #[serde(default)]
    panels: Vec<String>,
    #[serde(default)]
    vars: Map<String, Value>,
    #[serde(default)]
    selectors: Option<Selectors>,
}

#[derive(Deserialize)]
struct Selectors {
    version: u32,
    #[serde(default)]
    values: Map<String, Value>,
    rules: Vec<RuleSrc>,
}

#[derive(Deserialize)]
struct RuleSrc {
    id: String,
    panel: String,
    #[serde(rename = "match")]
    sel: String,
    #[serde(default)]
    under: Option<String>,
    set: Map<String, Value>,
}

pub fn parse_config(bytes: &[u8]) -> Result<Config, String> {
    let m: Msg = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let mut cfg = Config { detach: m.detach, ..Config::default() };
    let Some(sels) = m.selectors else { return Ok(cfg) };
    if sels.version != 1 {
        return Err(format!("selectors version {} not supported", sels.version));
    }
    for r in sels.rules {
        if !m.panels.contains(&r.panel) {
            continue;
        }
        let Some(sel) = Sel::parse(&r.sel) else {
            cfg.errors.push(format!("{}: bad match", r.id));
            continue;
        };
        let under = match r.under.as_deref().map(Sel::parse) {
            None => None,
            Some(Some(u)) => Some(u),
            Some(None) => {
                cfg.errors.push(format!("{}: bad under", r.id));
                continue;
            }
        };
        let mut set = Vec::new();
        for (prop, v) in &r.set {
            match resolve(v, &sels.values, &m.vars, 0) {
                Ok(s) => set.push((prop.clone(), s)),
                Err(e) => cfg.errors.push(format!("{}.{prop}: {e}", r.id)),
            }
        }
        cfg.rules.push(Rule { id: r.id, sel, under, set });
    }
    Ok(cfg)
}

fn resolve(v: &Value, values: &Map<String, Value>, vars: &Map<String, Value>, depth: u32) -> Result<Spec, String> {
    if depth > 8 {
        return Err("values nest too deep".into());
    }
    match v {
        Value::String(s) if s.starts_with('$') => {
            let named = values.get(&s[1..]).ok_or_else(|| format!("unknown value {s}"))?;
            let named = if named.get("type").is_some() {
                named
            } else {
                let m = vars.get("material").and_then(Value::as_str).unwrap_or("solid");
                named.get(m).ok_or_else(|| format!("{s} has no \"{m}\" variant"))?
            };
            resolve(named, values, vars, depth + 1)
        }
        Value::Object(o) => {
            let ty = o.get("type").and_then(Value::as_str).ok_or("missing type")?;
            let value = subst(o.get("value").and_then(Value::as_str).unwrap_or(""), vars)?;
            let mut props = Vec::new();
            if let Some(p) = o.get("props").and_then(Value::as_object) {
                for (k, pv) in p {
                    props.push((k.clone(), resolve(pv, values, vars, depth + 1)?));
                }
            }
            Ok(Spec { ty: ty.to_string(), value, props })
        }
        _ => Err("expected \"$name\" or {type, value}".into()),
    }
}

/// Replaces every `{name}` with the var's text.
fn subst(s: &str, vars: &Map<String, Value>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        let j = rest[i..].find('}').ok_or("unclosed {")? + i;
        let key = &rest[i + 1..j];
        match vars.get(key).ok_or_else(|| format!("unknown var {key}"))? {
            Value::String(x) => out.push_str(x),
            other => out.push_str(&other.to_string()),
        }
        rest = &rest[j + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Config {
    /// Rules that style an element of type `ty` named `name`; `has_ancestor` answers `under`.
    pub fn matching<'a>(&'a self, ty: &'a str, name: &'a str, has_ancestor: &'a dyn Fn(&Sel) -> bool) -> impl Iterator<Item = &'a Rule> + 'a {
        self.rules.iter().filter(move |r| r.sel.hit(ty, name) && r.under.as_ref().is_none_or(has_ancestor))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const GRID: &str = "Windows.UI.Xaml.Controls.Grid";

    #[test]
    fn selectors() {
        let s = Sel::parse("Windows.UI.Xaml.Controls.Grid#Root").unwrap();
        assert!(s.hit(GRID, "Root"));
        assert!(!s.hit(GRID, "Other"));
        assert!(!s.hit("Windows.UI.Xaml.Controls.Border", "Root"));
        let short = Sel::parse("Grid").unwrap();
        assert!(short.hit(GRID, ""));
        assert!(short.hit(GRID, "Anything"));
        assert!(!short.hit("My.GridView", ""));
        let named = Sel::parse(" #Root ").unwrap();
        assert!(named.hit("Any.Type", "Root"));
        assert!(Sel::parse("").is_none());
        assert!(Sel::parse("#").is_none());
    }

    fn msg(panels: &[&str], material: &str) -> Vec<u8> {
        json!({
            "panels": panels,
            "vars": {"surface": "#FF101010", "material": material, "radius": 8, "opacity": "0.6"},
            "selectors": {
                "version": 1,
                "values": {
                    "surface": {
                        "solid": {"type": "SolidColorBrush", "value": "{surface}"},
                        "acrylic": {"type": "AcrylicBrush", "props": {"TintOpacity": {"type": "Double", "value": "{opacity}"}}}
                    },
                    "round": {"type": "CornerRadius", "value": "{radius},{radius},0,0"}
                },
                "rules": [
                    {"id": "nc", "panel": "notification_center", "match": "Grid#Root", "set": {"Background": "$surface", "CornerRadius": "$round"}},
                    {"id": "nc.inner", "panel": "notification_center", "match": "Border", "under": "#Root", "set": {"Background": "$surface"}},
                    {"id": "start", "panel": "start", "match": "#StartRoot", "set": {"Background": "$surface"}},
                    {"id": "broken", "panel": "notification_center", "match": "#X", "set": {"A": "$missing", "B": {"type": "T", "value": "{nope}"}, "C": 5}}
                ]
            }
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn config_resolves_values_and_panels() {
        let c = parse_config(&msg(&["notification_center"], "solid")).unwrap();
        assert!(!c.detach);
        let ids: Vec<&str> = c.rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["nc", "nc.inner", "broken"], "rules of disabled panels are dropped");
        let nc = &c.rules[0];
        let bg = &nc.set.iter().find(|(p, _)| p == "Background").unwrap().1;
        assert_eq!(bg, &Spec { ty: "SolidColorBrush".into(), value: "#FF101010".into(), props: vec![] });
        let cr = &nc.set.iter().find(|(p, _)| p == "CornerRadius").unwrap().1;
        assert_eq!(cr.value, "8,8,0,0", "non-string vars are written as JSON text");
        assert_eq!(c.errors.len(), 3, "{:?}", c.errors);
        assert!(c.rules[2].set.is_empty());

        let a = parse_config(&msg(&["notification_center", "start"], "acrylic")).unwrap();
        let bg = &a.rules[0].set.iter().find(|(p, _)| p == "Background").unwrap().1;
        assert_eq!(bg.ty, "AcrylicBrush");
        assert_eq!(bg.props, vec![("TintOpacity".to_string(), Spec { ty: "Double".into(), value: "0.6".into(), props: vec![] })]);
        assert_eq!(a.rules.len(), 4);

        let missing = parse_config(&msg(&["notification_center"], "mica")).unwrap();
        assert!(missing.errors.iter().any(|e| e.contains("no \"mica\" variant")));
    }

    #[test]
    fn matching_uses_ancestors() {
        let c = parse_config(&msg(&["notification_center"], "solid")).unwrap();
        let yes = |s: &Sel| s.hit(GRID, "Root");
        let no = |_: &Sel| false;
        let ids = |ty, name, f: &dyn Fn(&Sel) -> bool| c.matching(ty, name, f).map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(GRID, "Root", &no), ["nc"]);
        assert_eq!(ids("Windows.UI.Xaml.Controls.Border", "", &yes), ["nc.inner"]);
        assert!(ids("Windows.UI.Xaml.Controls.Border", "", &no).is_empty());
    }

    #[test]
    fn detach_and_bad_input() {
        let c = parse_config(br#"{"detach": true}"#).unwrap();
        assert!(c.detach && c.rules.is_empty());
        assert!(parse_config(b"not json").is_err());
        assert!(parse_config(br#"{"selectors": {"version": 2, "rules": []}}"#).is_err());
        let vars = json!({"a": "x"});
        let vars = vars.as_object().unwrap();
        assert_eq!(subst("{a}-{a}", vars).unwrap(), "x-x");
        assert!(subst("{a", vars).is_err());
        assert!(subst("{b}", vars).is_err());
    }

    /// The shipped selectors file parses and every rule resolves with the vars Islet sends.
    #[test]
    fn shipped_selectors_resolve() {
        let sel: Value = serde_json::from_str(include_str!("../selectors.json")).unwrap();
        let all = ["notification_center", "calendar", "quick_settings", "media_flyout", "toasts", "start"];
        for material in ["solid", "acrylic"] {
            let m = json!({
                "panels": all,
                "vars": {"material": material, "surface": "#FF000000", "tint": "#FF000000", "tint_opacity": "0.6",
                         "stroke": "#29FFFFFF", "fg": "#FFFFFFFF", "accent": "#FFFFFFFF", "radius": "8", "theme": "Dark"},
                "selectors": sel,
            });
            let c = parse_config(m.to_string().as_bytes()).unwrap();
            assert!(c.errors.is_empty(), "{material}: {:?}", c.errors);
            for p in all {
                assert!(sel["rules"].as_array().unwrap().iter().any(|r| r["panel"] == p), "no rule for {p}");
            }
            assert!(c.rules.iter().all(|r| !r.set.is_empty()));
        }
    }
}
