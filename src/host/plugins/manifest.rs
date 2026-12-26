//! plugin.toml: what it holds (exports by list or by name), dependencies and permissions, and their checks.

use crate::host::api::programs;
use crate::host::plugins::order::{Dep, Order};
use crate::host::plugins::version::{Range, Version};
use crate::host::trust::net::{self, Host};
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use std::collections::BTreeMap;

/// one entry of [dependencies], every key written out:
/// `vibe = { version = "[0.1,)", required = false, order = "before" }`
/// (only `mps` is a bare range: it is always required and has no order)
pub(in crate::host) struct Dependency {
    pub(in crate::host) range: String,
    pub(in crate::host) required: bool,
    pub(in crate::host) order: Order,
}

pub(in crate::host) const DEP_EXAMPLE: &str = "{ version = \"[1.0,)\", required = true, order = \"after\" }";

pub(in crate::host) fn parse_dependency(name: &str, v: &toml::Value) -> Result<Dependency, String> {
    let toml::Value::Table(t) = v else {
        return Err(format!("dependency \"{name}\" must say its version, whether it is required, and its load order: {name} = {DEP_EXAMPLE}"));
    };
    for k in t.keys() {
        if !["version", "required", "order"].contains(&k.as_str()) {
            return Err(format!("dependency \"{name}\": unknown key \"{k}\" (it takes version, required and order)"));
        }
    }
    let missing = |k: &str| format!("dependency \"{name}\" has no {k}: {name} = {DEP_EXAMPLE}");
    let range = match t.get("version") {
        Some(toml::Value::String(r)) => r.clone(),
        Some(_) => return Err(format!("dependency \"{name}\": version must be a range string, like \"[1.0,)\"")),
        None => return Err(missing("version")),
    };
    let required = match t.get("required") {
        Some(toml::Value::Boolean(b)) => *b,
        Some(_) => return Err(format!("dependency \"{name}\": required must be true or false")),
        None => return Err(missing("required")),
    };
    let order = match t.get("order") {
        Some(toml::Value::String(o)) => match o.as_str() {
            "auto" => Order::Auto,
            "after" => Order::After,
            "before" => Order::Before,
            _ => return Err(format!("dependency \"{name}\": order is \"after\", \"before\" or \"auto\", not \"{o}\"")),
        },
        Some(_) => return Err(format!("dependency \"{name}\": order must be \"after\", \"before\" or \"auto\"")),
        None => return Err(missing("order")),
    };
    Ok(Dependency { range, required, order })
}

/// a manifest's version and dependencies, checked; the "mps" dependency is required and
/// is checked here against this app's version
pub(in crate::host) fn check_manifest(name: &str, m: &Manifest, mps: &Version) -> Result<(Version, Vec<Dep>), String> {
    let version = Version::parse(m.version.as_deref().ok_or("plugin.toml has no version")?)?;
    let Some(dep) = m.dependencies.get("mps") else {
        return Err(format!("plugin.toml must say which mps versions it works with, for example\n    [dependencies]\n    mps = \"[{}.{},)\"", mps_major(mps).0, mps_major(mps).1));
    };
    let toml::Value::String(mps_range) = dep else {
        return Err("the mps dependency is just a range, mps = \"[0.1,)\": it is always required and has no load order".into());
    };
    let range = Range::parse(mps_range)?;
    if !range.contains(mps) {
        return Err(format!("it works with mps {range}, and this is mps {mps}"));
    }
    m.pages()?;
    let mut deps = Vec::new();
    for (d, dep) in &m.dependencies {
        if d == "mps" {
            continue;
        }
        if d == name {
            return Err("it lists itself as a dependency".into());
        }
        let dep = parse_dependency(d, dep)?;
        deps.push(Dep { name: d.clone(), range: Range::parse(&dep.range)?, required: dep.required, order: dep.order });
    }
    Ok((version, deps))
}

pub(in crate::host) fn mps_major(v: &Version) -> (String, String) {
    let t = v.to_string();
    let mut it = t.split('.');
    (it.next().unwrap_or("0").to_string(), it.next().unwrap_or("0").to_string())
}

/// the manifest, plugin.toml
#[derive(serde::Deserialize)]
pub(crate) struct Manifest {
    pub name: Option<String>,
    pub version: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    /// its repository's page, and where its bugs are reported if that's elsewhere (`pages`)
    pub repository: Option<String>,
    pub issues: Option<String>,
    /// an icon's name ("movie"), or a picture in its folder ("icon.png")
    pub icon: Option<String>,
    #[serde(default)]
    pub dependencies: BTreeMap<String, toml::Value>,
    /// modules other plugins may use: require("name:module")
    #[serde(default)]
    pub exports: Exports,
    /// what it may ask the user for (`declared`)
    #[serde(default)]
    pub permissions: BTreeMap<String, toml::Value>,
}

/// The permissions a plugin says it needs: it's never asked about for others, whatever trust.toml has.
/// `network = true` is any site and device, `network = ["example.com", "*.example.com"]` only these websites;
/// `programs = ["ffprobe"]` only these programs
#[derive(Default, Clone, Debug, PartialEq)]
pub(crate) struct Declared(BTreeMap<Kind, Option<Vec<String>>>);

impl Declared {
    pub fn has(&self, kind: Kind) -> bool {
        self.0.contains_key(&kind)
    }
    /// whether it says it needs this (`Want::Anything`: all of the kind)
    pub fn allows(&self, kind: Kind, want: &Want) -> bool {
        match (self.0.get(&kind), want) {
            (None, _) => false,
            (Some(None), _) => true,
            (Some(Some(sites)), Want::Site(h)) => sites.iter().any(|s| match s.strip_prefix('*') {
                Some(end) => h.len() > end.len() && h.ends_with(end),
                None => s == h,
            }),
            (Some(Some(l)), Want::Program(p)) => l.iter().any(|n| if n.starts_with('/') { *p == std::path::Path::new(n) } else { programs::goes_by(p, n) }),
            (Some(Some(_)), _) => false,
        }
    }
    /// each kind, and its sites or programs if it's only for some
    pub fn iter(&self) -> impl Iterator<Item = (Kind, Option<&[String]>)> {
        self.0.iter().map(|(k, s)| (*k, s.as_deref()))
    }
}

impl Manifest {
    /// its repository and its issues, as addresses to open and add to: https, and no "/" at the end
    pub fn pages(&self) -> Result<[Option<String>; 2], String> {
        let page = |key: &str, v: &Option<String>| match v {
            None => Ok(None),
            Some(v) => {
                let good = v.starts_with("https://") && !v.contains(|c: char| c.is_whitespace() || c.is_control() || "?#\\".contains(c)) && crate::host::api::files::open::site(v).is_ok();
                if good { Ok(Some(v.trim_end_matches('/').to_string())) } else { Err(format!("plugin.toml: {key} is a page's address, like \"https://github.com/someone/something\", not \"{v}\"")) }
            }
        };
        Ok([page("repository", &self.repository)?, page("issues", &self.issues)?])
    }

    pub fn declared(&self) -> Result<Declared, String> {
        let mut out = BTreeMap::new();
        for (key, v) in &self.permissions {
            let Some(kind) = Kind::from_key(key) else {
                let keys: Vec<&str> = Kind::ALL.iter().map(|k| k.key()).collect();
                return Err(format!("plugin.toml: [permissions] has \"{key}\", which is none of {}", keys.join(", ")));
            };
            let sites = match v {
                toml::Value::Boolean(true) => None,
                toml::Value::Array(a) if kind == Kind::Network && !a.is_empty() => Some(a.iter().map(website).collect::<Result<_, _>>()?),
                toml::Value::Array(a) if kind == Kind::Programs && !a.is_empty() => Some(a.iter().map(program).collect::<Result<_, _>>()?),
                _ if kind == Kind::Programs => return Err("plugin.toml: programs in [permissions] is true, or a list of programs, like [\"ffprobe\"]".into()),
                _ if kind == Kind::Network => return Err("plugin.toml: network in [permissions] is true, or a list of websites, like [\"example.com\", \"*.example.com\"]".into()),
                _ => return Err(format!("plugin.toml: {key} in [permissions] can only be true (leave it out if it isn't needed)")),
            };
            out.insert(kind, sites);
        }
        Ok(Declared(out))
    }
}

/// a site by its name alone, "example.com", or "*.example.com" for all under it. None if it's no name
pub(crate) fn site(given: &str) -> Option<Host> {
    let (star, name) = given.strip_prefix("*.").map_or(("", given), |n| ("*.", n));
    let host = crate::host::api::files::open::site(&format!("https://{name}")).ok().filter(|h| h.eq_ignore_ascii_case(name))?;
    Some(match net::host(&host) {
        // (numbers have nothing under them)
        Host::Site(h) if !star.is_empty() && h.ends_with(|c: char| c.is_ascii_digit()) => return None,
        Host::Site(h) => Host::Site(format!("{star}{h}")),
        other => other,
    })
}

/// one of the websites a plugin lists: "example.com", or "*.example.com" for all under it
fn website(v: &toml::Value) -> Result<String, String> {
    match site(v.as_str().unwrap_or_default()) {
        Some(Host::Site(h)) => Ok(h),
        Some(_) => Err(format!("plugin.toml: {v} in [permissions] is a device on the user's network: for those, network must be true")),
        None => Err(format!("plugin.toml: {v} in [permissions] is no website's name, like \"example.com\" or \"*.example.com\"")),
    }
}

/// one of the programs a plugin lists: its name, or a full path
fn program(v: &toml::Value) -> Result<String, String> {
    match v.as_str() {
        Some(n) if !n.is_empty() && !n.ends_with('/') && (n.starts_with('/') || !n.contains('/')) => Ok(n.into()),
        _ => Err(format!("plugin.toml: {v} in [permissions] is no program's name, like \"ffprobe\", or full path")),
    }
}

/// What a plugin exports: each module by a name of its own, which stays when the file moves. plugin.toml
/// gives a list of modules (each named by its path, `["widgets"]`) or a table of names and paths
/// (`{ fields = "settings.fields" }`).
#[derive(Default, Clone)]
pub(crate) struct Exports(Vec<(String, String)>);

impl Exports {
    /// the module's path for a name other plugins use
    pub fn path(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, p)| p.as_str())
    }
    /// (name, path) of each
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(n, p)| (n.as_str(), p.as_str()))
    }
    pub fn names(&self) -> Vec<&str> {
        self.0.iter().map(|(n, _)| n.as_str()).collect()
    }
}

impl<'de> serde::Deserialize<'de> for Exports {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Given {
            List(Vec<String>),
            Table(BTreeMap<String, String>),
        }
        let given = Given::deserialize(d).map_err(|_| serde::de::Error::custom("exports is a list of modules, or a table of names and modules"))?;
        Ok(Exports(match given {
            Given::List(l) => l.into_iter().map(|m| (m.clone(), m)).collect(),
            Given::Table(t) => t.into_iter().collect(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_by_list_or_by_name() {
        let m: Manifest = toml::from_str(r#"exports = ["widgets"]"#).unwrap();
        assert_eq!(m.exports.path("widgets"), Some("widgets"));
        let m: Manifest = toml::from_str(r#"exports = { fields = "settings.fields", widgets = "widgets" }"#).unwrap();
        assert_eq!(m.exports.path("fields"), Some("settings.fields"));
        assert_eq!(m.exports.path("settings.fields"), None);
        assert_eq!(m.exports.names(), ["fields", "widgets"]);
        assert!(toml::from_str::<Manifest>("exports = 3").is_err());
        let m: Manifest = toml::from_str("").unwrap();
        assert!(m.exports.names().is_empty());
    }

    #[test]
    fn pages_are_addresses() {
        let m = |t: &str| toml::from_str::<Manifest>(t).unwrap().pages();
        assert_eq!(m(""), Ok([None, None]));
        assert_eq!(m(r#"repository = "https://github.com/a/b/""#), Ok([Some("https://github.com/a/b".into()), None]));
        assert_eq!(m(r#"issues = "https://bugs.a.org/x""#), Ok([None, Some("https://bugs.a.org/x".into())]));
        for bad in ["", "github.com/a/b", "http://github.com/a/b", "file:///etc/passwd", "https://", "https://me@a.org/x", "https://a.org\\\\@b.org", "https://a.org/x y", "https://a.org/x?y", "https://a.org/x#y"] {
            assert!(m(&format!("repository = \"{bad}\"")).is_err(), "{bad}");
            assert!(m(&format!("issues = \"{bad}\"")).is_err(), "{bad}");
        }
    }

    #[test]
    fn permissions_are_declared() {
        let d = |t: &str| toml::from_str::<Manifest>(&format!("[permissions]\n{t}")).unwrap().declared();
        let site = |s: &str| Want::Site(s.into());
        let none = d("").unwrap();
        assert!(!none.has(Kind::Network) && !none.allows(Kind::Mpv, &Want::Anything));
        let all = d("network = true\nread_files = true").unwrap();
        assert!(all.allows(Kind::Network, &site("a.org")) && all.allows(Kind::Network, &Want::Device("10.0.0.2".into())) && all.allows(Kind::Network, &Want::Anything));
        assert!(all.allows(Kind::ReadFiles, &Want::Path("/x".into())) && !all.allows(Kind::WriteFiles, &Want::Path("/x".into())));
        let some = d(r#"network = ["API.a.org", "*.b.org"]"#).unwrap();
        for h in ["api.a.org", "x.b.org", "x.y.b.org"] {
            assert!(some.allows(Kind::Network, &site(h)), "{h}");
        }
        for h in ["a.org", "x.api.a.org", "b.org", "xb.org", ".b.org", "b.org.evil.com"] {
            assert!(!some.allows(Kind::Network, &site(h)), "{h}");
        }
        let sh = programs::find(b"sh").unwrap();
        let (run, full) = (d(r#"programs = ["sh"]"#).unwrap(), d(&format!("programs = [{:?}]", sh.to_str().unwrap())).unwrap());
        assert!(run.allows(Kind::Programs, &Want::Program(sh.clone())) && full.allows(Kind::Programs, &Want::Program(sh)));
        assert!(!run.allows(Kind::Programs, &Want::Program("/tmp/sh".into())) && !full.allows(Kind::Programs, &Want::Program("/tmp/sh".into())) && !run.allows(Kind::Programs, &Want::Anything));
        assert!(!some.allows(Kind::Network, &Want::Anything) && !some.allows(Kind::Network, &Want::Device("10.0.0.2".into())));
        for bad in ["everything = true", "mpv = false", "read_files = [\"/x\"]", "network = false", "network = []", "network = [3]", "network = [\"*\"]", "network = [\"a.org/x\"]", "network = [\"https://a.org\"]", "network = [\"localhost\"]", "network = [\"192.168.1.2\"]", "network = [\"a.*.org\"]", "programs = []", "programs = \"sh\"", "programs = [\"bin/sh\"]", "programs = [\"\"]"] {
            assert!(d(bad).is_err(), "{bad}");
        }
    }
}
