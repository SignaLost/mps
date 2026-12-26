//! config.toml in mps's config folder: the user's settings for mps itself, and mpv's options (`[mpv]`), which are handed to
//! mpv as it starts. mps only reads it. A mistake in it is said in the log, and what's right still counts.

use crate::app::paths::home;
use crate::mpv::PVal;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use toml::de::{DeTable, DeValue};

pub(in crate) const FILE: &str = "config.toml";

#[derive(Debug, PartialEq)]
pub(in crate) struct Config {
    /// what draws the interface: "opengl" or "vulkan" (None: whichever works)
    pub graphics: Option<String>,
    /// whether mpv's own image goes to the compositor while there's nothing else to show (video/direct.rs)
    pub video_direct: bool,
    /// mpv's options, in the order they're written: a later one can change what an earlier one set (`profile`, `include`)
    pub mpv: Vec<(String, PVal)>,
}

impl Default for Config {
    fn default() -> Config {
        Config { graphics: None, video_direct: true, mpv: vec![] }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// once, at the start
pub(in crate) fn read(dir: &Path) -> &'static Config {
    CONFIG.get_or_init(|| {
        let file = dir.join(FILE);
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Config::default(),
            Err(e) => {
                eprintln!("[mps] {}: {e}", file.display());
                return Config::default();
            }
        };
        let (config, wrong) = parse(&text, dir);
        for w in wrong {
            eprintln!("[mps] {FILE}: {w}");
        }
        config
    })
}

pub(in crate) fn get() -> &'static Config {
    static NONE: OnceLock<Config> = OnceLock::new();
    CONFIG.get().unwrap_or_else(|| NONE.get_or_init(Config::default))
}

/// what's in it, and what's wrong with it
fn parse(text: &str, dir: &Path) -> (Config, Vec<String>) {
    let (mut c, mut wrong) = (Config::default(), vec![]);
    let table = match DeTable::parse(text) {
        Ok(t) => t.into_inner(),
        Err(e) => return (c, vec![format!("nothing in it counts until this is right:\n{e}")]),
    };
    for (key, value) in &table {
        match (key.get_ref().as_ref(), value.get_ref()) {
            ("graphics", DeValue::String(s)) if matches!(s.as_ref(), "auto" | "opengl" | "vulkan") => c.graphics = Some(s.to_string()).filter(|s| s != "auto"),
            ("graphics", _) => wrong.push(r#"graphics is "auto", "opengl" or "vulkan""#.into()),
            ("video_direct", DeValue::Boolean(b)) => c.video_direct = *b,
            ("video_direct", _) => wrong.push("video_direct is true or false".into()),
            ("mpv", DeValue::Table(t)) => {
                // (the table itself is sorted by name)
                let mut options: Vec<_> = t.iter().collect();
                options.sort_by_key(|(k, _)| k.span().start);
                for (k, v) in options {
                    let name = k.get_ref().to_string();
                    match option(v.get_ref()) {
                        Some(PVal::Str(file)) if name == "include" => match included(&file, dir) {
                            Ok(f) => c.mpv.push((name, PVal::Str(f))),
                            Err(e) => wrong.push(e),
                        },
                        Some(v) => c.mpv.push((name, v)),
                        None => wrong.push(format!("mpv.{name}: mpv has no option with such a value")),
                    }
                }
            }
            ("mpv", _) => wrong.push("mpv's options go under [mpv]".into()),
            (other, _) => wrong.push(format!(r#"there's no setting "{other}" (mpv's options go under [mpv])"#)),
        }
    }
    (c, wrong)
}

/// a file of mpv's options: beside config.toml, unless it says where
fn included(file: &str, dir: &Path) -> Result<String, String> {
    let path: PathBuf = file.strip_prefix("~/").map_or_else(|| dir.join(file), |f| home().join(f));
    if path.is_file() { Ok(path.to_string_lossy().into_owned()) } else { Err(format!("mpv.include: there's no file {}", path.display())) }
}

/// a value as mpv would have it written
fn word(v: &DeValue) -> Option<String> {
    Some(match v {
        DeValue::String(s) => s.to_string(),
        DeValue::Integer(i) => i64::from_str_radix(i.as_str(), i.radix()).ok()?.to_string(),
        DeValue::Float(f) => f.as_str().parse::<f64>().ok()?.to_string(),
        DeValue::Boolean(b) => if *b { "yes" } else { "no" }.into(),
        _ => return None,
    })
}

/// ... or, for mpv's lists (`alang`) and lists with names (`script-opts`), an array or a table of those
fn option(v: &DeValue) -> Option<PVal> {
    match v {
        DeValue::Array(a) => a.iter().map(|v| word(v.get_ref()).map(PVal::Str)).collect::<Option<_>>().map(PVal::List),
        DeValue::Table(t) => t.iter().map(|(k, v)| Some((k.get_ref().to_string(), PVal::Str(word(v.get_ref())?)))).collect::<Option<_>>().map(PVal::Map),
        v => word(v).map(PVal::Str),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> PVal {
        PVal::Str(v.into())
    }

    #[test]
    fn as_written() {
        let (c, wrong) = parse(
            "graphics = \"opengl\"\nvideo_direct = false\n[mpv]\nprofile = \"fast\"\nscale = \"bilinear\"\nalang = [\"jpn\", \"ja\"]\nosd-bar = false\nsub-font-size = 44\nsub-scale = 1.50\nscript-opts = { a-b = 1 }\n",
            Path::new("/c"),
        );
        assert_eq!(wrong, Vec::<String>::new());
        assert_eq!((c.graphics.as_deref(), c.video_direct), (Some("opengl"), false));
        let want = [("profile", s("fast")), ("scale", s("bilinear")), ("alang", PVal::List(vec![s("jpn"), s("ja")])), ("osd-bar", s("no")), ("sub-font-size", s("44")), ("sub-scale", s("1.5")), ("script-opts", PVal::Map(vec![("a-b".into(), s("1"))]))];
        assert_eq!(c.mpv, want.map(|(k, v)| (k.to_string(), v)));
    }

    #[test]
    fn mistakes() {
        let (c, wrong) = parse("graphics = \"metal\"\nvideo_direct = \"no\"\nhwdec = \"auto\"\n[mpv]\nvolume = 50\ninclude = \"/none/x.conf\"\nalang = [[\"a\"]]\n", Path::new("/c"));
        assert_eq!((c.graphics, c.video_direct, c.mpv), (None, true, vec![("volume".to_string(), s("50"))]));
        assert_eq!(wrong.len(), 5, "{wrong:?}");
        let (c, wrong) = parse("[mpv]\nvolume = 50\nhwdec = auto\n", Path::new("/c"));
        assert_eq!(c, Config::default());
        assert!(wrong[0].contains("line 3"), "{wrong:?}");
    }
}
