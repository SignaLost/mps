//! Asking the user before a plugin does something risky: a web request, reading or
//! writing files outside its own folders, running a program (and the same things through
//! mpv's own commands: see guard.rs), changing another plugin's settings.
//!
//! The answer comes from a desktop dialog (crate::prompt). While it is open, playback
//! pauses, every plugin is frozen (the asking call doesn't return, and nothing else runs
//! on the plugin thread), and clicks and keys on the window are dropped. The action
//! itself is only carried out after a yes.
//!
//! An answer is for one kind of permission (network, files, programs, ...): there is no answer
//! for all of them. For websites, files and other apps it's for one site or folder (scope.rs), or
//! for any if the user says so; the closest answer counts. It holds for the rest of the session;
//! with "Remember" ticked it is kept in trust.toml in mps's config folder, which
//! plugins can neither read nor write.
//!
//! "Any website" leaves out the devices on the user's network, each asked about by itself, and what
//! mpv opens (`Kind::Streams`): it follows links by itself, so there's no telling where it goes.
//!
//! A plugin says in its plugin.toml which kinds it needs (`Declared`). Any other is refused without asking, also when
//! trust.toml has a Yes for it.
//!
//! After three times No to one kind a plugin isn't asked about for it again this session.

use crate::host::trust::net::{self, Host};
use crate::host::trust::scope::{closed, covers, Scope, Want};
use crate::host::{log, State};
use crate::mpv::PVal;
use crate::prompt::{self, Answer, Request};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

/// set while a prompt is open: the window drops input instead of passing it on
pub static INPUT_BLOCKED: AtomicBool = AtomicBool::new(false);

/// the kinds of permission a plugin can be given
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// web requests
    Network,
    /// mpv opening network addresses, which can lead it to any other
    Streams,
    /// reading files outside the plugin's own folders
    ReadFiles,
    /// writing or deleting files outside the plugin's own folders
    WriteFiles,
    /// running programs
    Programs,
    /// opening things in other apps (a link in the browser)
    OpenApps,
    /// reading the clipboard, and changing what's on it
    Clipboard,
    /// mpv beyond mps's own calls: raw commands (player.command) and settings that
    /// aren't plainly safe. Unsafe: mpv can run programs, write files and load code
    Mpv,
    /// changing other plugins' settings, or pressing their settings' buttons (never reading their secrets)
    Settings,
    /// seeing what other plugins were allowed or refused, and taking answers back (never giving one)
    Permissions,
}

impl Kind {
    pub const ALL: [Kind; 10] = [Kind::Network, Kind::Streams, Kind::ReadFiles, Kind::WriteFiles, Kind::Programs, Kind::OpenApps, Kind::Clipboard, Kind::Mpv, Kind::Settings, Kind::Permissions];
    /// its name in trust.toml
    pub fn key(self) -> &'static str {
        match self {
            Kind::Network => "network",
            Kind::Streams => "streams",
            Kind::ReadFiles => "read_files",
            Kind::WriteFiles => "write_files",
            Kind::Programs => "programs",
            Kind::OpenApps => "open_apps",
            Kind::Clipboard => "clipboard",
            Kind::Mpv => "mpv",
            Kind::Settings => "settings",
            Kind::Permissions => "permissions",
        }
    }
    pub fn from_key(k: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|x| x.key() == k)
    }
    /// whether answers are for one site or folder
    pub fn scoped(self) -> bool {
        matches!(self, Kind::Network | Kind::ReadFiles | Kind::WriteFiles | Kind::OpenApps | Kind::Programs)
    }
    /// the button for any site or folder
    fn any(self) -> &'static str {
        match self {
            Kind::Network => "Any Website",
            Kind::OpenApps => "Anything",
            Kind::Programs => "Any Program",
            _ => "Any Folder",
        }
    }
    /// what the prompt says a plugin wants with a site, folder or file
    fn wants(self) -> &'static str {
        match self {
            Kind::ReadFiles => "read",
            Kind::WriteFiles => "change files in",
            Kind::OpenApps => "open",
            Kind::Programs => "run",
            _ => "access",
        }
    }
    /// what the prompt says a plugin wants, for kinds that are given whole: all that a Yes covers
    fn whole(self) -> Option<&'static str> {
        Some(match self {
            Kind::Streams => "stream from any address",
            Kind::Clipboard => "use the clipboard",
            Kind::Settings => "change other plugins' settings",
            Kind::Permissions => "manage plugins' permissions",
            Kind::Mpv => "use all of mpv and run programs",
            Kind::Network | Kind::ReadFiles | Kind::WriteFiles | Kind::OpenApps | Kind::Programs => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Decision {
    Trusted,
    Denied,
}

impl Decision {
    fn word(self) -> &'static str {
        match self {
            Decision::Trusted => "trusted",
            Decision::Denied => "denied",
        }
    }
    fn from_word(w: &str) -> Option<Decision> {
        match w {
            "trusted" => Some(Decision::Trusted),
            "denied" => Some(Decision::Denied),
            _ => None,
        }
    }
}

/// what's decided for one kind: for any target, and for single websites or folders (by `Scope::key`)
#[derive(Default, Clone, Debug, PartialEq)]
struct Answers {
    any: Option<Decision>,
    scoped: BTreeMap<String, Decision>,
}

/// what was decided for one plugin, per kind
#[derive(Default, Clone, Debug, PartialEq)]
struct PluginTrust {
    kinds: BTreeMap<Kind, Answers>,
}

/// one answer, as `shell.permissions.list` tells it
#[derive(Debug, PartialEq)]
pub struct Given {
    pub plugin: String,
    pub kind: Kind,
    /// by its key in trust.toml: "*" is any
    pub target: String,
    pub allowed: bool,
    pub remembered: bool,
}

pub struct Trust {
    path: PathBuf,
    remembered: BTreeMap<String, PluginTrust>,
    session: BTreeMap<String, PluginTrust>,
    /// how often the user said No this session, by plugin and kind
    noes: BTreeMap<(String, Kind), u32>,
    /// what plugins (by number) wanted without saying so in plugin.toml: told once in the log
    undeclared: BTreeSet<(usize, Kind)>,
}

/// after this many, a plugin isn't asked about for that kind again
const ENOUGH: u32 = 3;

/// reads trust.toml's text: the answers, and what was wrong with it (said in the log)
fn parse(text: &str) -> (BTreeMap<String, PluginTrust>, Vec<String>) {
    let mut out: BTreeMap<String, PluginTrust> = BTreeMap::new();
    let mut said = vec![];
    let t = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => return (out, vec![format!("{e}; every plugin will be asked")]),
    };
    for (k, v) in &t {
        if k != "plugins" {
            said.push(format!("unknown section [{k}]; ignored"));
            continue;
        }
        let Some(plugins) = v.as_table() else {
            said.push("[plugins] must be a section; ignored".into());
            continue;
        };
        for (name, entry) in plugins {
            let Some(entry) = entry.as_table() else {
                said.push(format!("plugins.{name} must be a section, like [plugins.{name}] with network = \"trusted\"; ignored"));
                continue;
            };
            let mut pt = PluginTrust::default();
            for (key, value) in entry {
                let Some(kind) = Kind::from_key(key) else {
                    let keys: Vec<&str> = Kind::ALL.iter().map(|k| k.key()).collect();
                    said.push(format!("plugins.{name}.{key} is not {}; ignored", keys.join(", ")));
                    continue;
                };
                let mut a = Answers::default();
                match value {
                    toml::Value::String(w) => match Decision::from_word(w) {
                        Some(d) => a.any = Some(d),
                        None => said.push(format!("plugins.{name}.{key} must be \"trusted\" or \"denied\"; ignored")),
                    },
                    toml::Value::Table(_) if !kind.scoped() => said.push(format!("plugins.{name}.{key} has no sites or folders: it must be \"trusted\" or \"denied\"; ignored")),
                    toml::Value::Table(scopes) => {
                        for (scope, w) in scopes {
                            let fits = match kind {
                                Kind::Network => !scope.contains('/'),
                                Kind::OpenApps => scope.starts_with('/') || !scope.contains('/'),
                                _ => scope.starts_with('/'),
                            };
                            if scope != "*" && !fits {
                                said.push(format!("plugins.{name}.{key}.\"{scope}\" must be \"*\", {}; ignored", if kind == Kind::Network { "or a site's name, like \"example.com\" or \"*.example.com\"" } else { "or a full path, with a \"/\" at the end for a folder with everything in it" }));
                                continue;
                            }
                            match w.as_str().and_then(Decision::from_word) {
                                Some(d) if scope == "*" => a.any = Some(d),
                                Some(d) => {
                                    a.scoped.insert(scope.clone(), d);
                                }
                                None => said.push(format!("plugins.{name}.{key}.\"{scope}\" must be \"trusted\" or \"denied\"; ignored")),
                            }
                        }
                    }
                    _ => said.push(format!("plugins.{name}.{key} must be \"trusted\" or \"denied\"; ignored")),
                }
                pt.kinds.insert(kind, a);
            }
            out.insert(name.clone(), pt);
        }
    }
    (out, said)
}

/// trust.toml's text for these answers
fn text(remembered: &BTreeMap<String, PluginTrust>) -> String {
    let mut s = String::from(
        "# mps's remembered answers to plugin permission prompts.\n\
         # Per plugin and kind of permission: network, streams, read_files, write_files, programs, open_apps,\n\
         # clipboard, mpv, settings, permissions. \"trusted\" allows without asking, \"denied\" refuses without asking.\n\
         # network, read_files, write_files, open_apps and programs can be for single sites, folders or programs\n\
         # (\"/a/folder/\" with everything in it, \"/a/file\" only that, \"*.example.com\" every site under it; \"*\" is any).\n\
         # The closest answer counts.\n\
         # Remove a line to be asked again.\n",
    );
    let key = |name: &str| {
        let bare = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if bare { name.to_string() } else { toml::Value::String(name.to_string()).to_string() }
    };
    for (name, t) in remembered {
        if t.kinds.values().all(|a| a.any.is_none() && a.scoped.is_empty()) {
            continue;
        }
        if t.kinds.values().any(|a| a.scoped.is_empty() && a.any.is_some()) {
            s.push_str(&format!("\n[plugins.{}]\n", key(name)));
        }
        // (plain answers first: a TOML section's tables come after its keys)
        for (k, a) in t.kinds.iter().filter(|(_, a)| a.scoped.is_empty()) {
            if let Some(d) = a.any {
                s.push_str(&format!("{} = \"{}\"\n", k.key(), d.word()));
            }
        }
        for (k, a) in t.kinds.iter().filter(|(_, a)| !a.scoped.is_empty()) {
            s.push_str(&format!("\n[plugins.{}.{}]\n", key(name), k.key()));
            if let Some(d) = a.any {
                s.push_str(&format!("\"*\" = \"{}\"\n", d.word()));
            }
            for (scope, d) in &a.scoped {
                s.push_str(&format!("{} = \"{}\"\n", toml::Value::String(scope.clone()), d.word()));
            }
        }
    }
    s
}

impl Trust {
    pub fn load(config: &std::path::Path) -> Trust {
        let path = config.join("trust.toml");
        let mut remembered = BTreeMap::new();
        if let Ok(s) = std::fs::read_to_string(&path) {
            let (r, said) = parse(&s);
            remembered = r;
            for m in said {
                log("mps", "error", &format!("{}: {m}", path.display()));
            }
        }
        Trust { path, remembered, session: BTreeMap::new(), noes: BTreeMap::new(), undeclared: BTreeSet::new() }
    }

    /// a plugin's answers for a kind: the remembered ones, and this session's
    fn answers(&self, plugin: &str, kind: Kind) -> (Answers, Answers) {
        let of = |m: &'_ BTreeMap<String, PluginTrust>| m.get(plugin).and_then(|t| t.kinds.get(&kind)).cloned().unwrap_or_default();
        (of(&self.remembered), of(&self.session))
    }

    /// the decision for what a plugin wants, and whether it was remembered: the closest one (of two alike the
    /// remembered one)
    fn decision(&self, plugin: &str, kind: Kind, want: &Want) -> Option<(Decision, bool)> {
        let (kept, now) = self.answers(plugin, kind);
        Trust::closest(&kept, &now, want)
    }

    fn closest(kept: &Answers, now: &Answers, want: &Want) -> Option<(Decision, bool)> {
        let text = want.text();
        // (a device is only ever meant by its own address)
        let fits = |k: &str| !k.starts_with("*.") || matches!(want, Want::Site(_));
        let closest = [(now, false), (kept, true)]
            .into_iter()
            .flat_map(|(a, r)| a.scoped.iter().map(move |(k, d)| (k, *d, r)))
            .filter(|(k, d, _)| *want != Want::Anything && fits(k) && covers(k, &text) && (*d == Decision::Denied || !closed(k, &text)))
            .max_by_key(|(k, _, r)| (k.trim_start_matches('*').len(), *r));
        if let Some((_, d, r)) = closest {
            return Some((d, r));
        }
        let any = kept.any.map(|d| (d, true)).or(now.any.map(|d| (d, false)));
        // (any website is no device here, and any folder no hidden one)
        any.filter(|(d, _)| *d == Decision::Denied || matches!(want, Want::Program(_)) || !matches!(want, Want::Device(_)) && !closed("*", &text))
    }

    /// the answers for single sites or folders that are No
    fn denied(&self, plugin: &str, kind: Kind) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for m in [&self.remembered, &self.session] {
            if let Some(a) = m.get(plugin).and_then(|t| t.kinds.get(&kind)) {
                out.extend(a.scoped.iter().filter(|(_, d)| **d == Decision::Denied).map(|(k, _)| k.clone()));
            }
        }
        out
    }

    /// takes over what's in trust.toml now: another mps may have written answers since, and the user may have taken some
    /// away, or all. False if it can't be read as it is: what's in it is the user's to mend, and writing it anew would
    /// lose it
    fn read_again(&mut self) -> bool {
        match std::fs::read_to_string(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.remembered.clear(),
            Ok(t) if t.parse::<toml::Table>().is_ok() => self.remembered = parse(&t).0,
            _ => return false,
        }
        true
    }

    /// every answer there is, or one plugin's: those that count (a remembered one over the same of this session)
    pub fn list(&mut self, of: Option<&str>) -> Vec<Given> {
        self.read_again();
        let mut all: BTreeMap<(String, Kind, String), (Decision, bool)> = BTreeMap::new();
        for (m, remembered) in [(&self.session, false), (&self.remembered, true)] {
            for (plugin, t) in m.iter().filter(|(p, _)| of.is_none_or(|of| of == *p)) {
                for (kind, a) in &t.kinds {
                    let any = a.any.map(|d| ("*".to_string(), d));
                    for (key, d) in any.into_iter().chain(a.scoped.iter().map(|(k, d)| (k.clone(), *d))) {
                        all.insert((plugin.clone(), *kind, key), (d, remembered));
                    }
                }
            }
        }
        all.into_iter().map(|((plugin, kind, target), (d, remembered))| Given { plugin, kind, target, allowed: d == Decision::Trusted, remembered }).collect()
    }

    /// takes an answer back, remembered or not: it's asked about again. False if there's none. A No that a wider Yes
    /// would then allow stays: taking back must never give anything
    pub fn forget(&mut self, plugin: &str, kind: Kind, key: &str) -> Result<bool, String> {
        if !self.read_again() {
            return Err(format!("{} can't be read as it is, so it's left alone", self.path.display()));
        }
        fn take(a: &mut Answers, key: &str) -> Option<Decision> {
            if key == "*" { a.any.take() } else { a.scoped.remove(key) }
        }
        let (mut kept, mut now) = self.answers(plugin, kind);
        let (was, was_now) = (take(&mut kept, key), take(&mut now, key));
        let Some(d) = was.or(was_now) else { return Ok(false) };
        if d == Decision::Denied && key != "*" {
            let text = if key == "/" { key } else { key.trim_end_matches('/') }.to_string();
            let device = kind == Kind::Network && matches!(net::host(key), Host::Device(_));
            // (the keys are held against a text, whatever it's of; only devices are apart)
            let want = if device { Want::Device(text) } else if kind == Kind::Programs { Want::Program(text.into()) } else { Want::Site(text) };
            if let Some((Decision::Trusted, _)) = Trust::closest(&kept, &now, &want) {
                return Err("take back the wider Yes first".into());
            }
        }
        for m in [&mut self.remembered, &mut self.session] {
            if let Some(a) = m.get_mut(plugin).and_then(|t| t.kinds.get_mut(&kind)) {
                take(a, key);
            }
        }
        if d == Decision::Denied {
            self.noes.remove(&(plugin.to_string(), kind));
        }
        if was.is_some() {
            self.save()?;
        }
        Ok(true)
    }

    fn record(&mut self, plugin: &str, kind: Kind, scopes: &[Scope], d: Decision, mut remember: bool) {
        if remember && !self.read_again() {
            log("mps", "error", &format!("{} can't be read as it is, so it's left alone, and this answer holds only until mps closes", self.path.display()));
            remember = false;
        }
        let map = if remember { &mut self.remembered } else { &mut self.session };
        let a = map.entry(plugin.to_string()).or_default().kinds.entry(kind).or_default();
        for s in scopes {
            match s {
                Scope::Anything => a.any = Some(d),
                s => {
                    a.scoped.insert(s.key(), d);
                }
            }
        }
        self.tidy(plugin, kind);
        if d == Decision::Denied {
            *self.noes.entry((plugin.to_string(), kind)).or_default() += 1;
        }
        if remember {
            if let Err(e) = self.save() {
                log("mps", "error", &e);
            }
        }
    }

    /// takes out each Yes for a folder or file that a wider Yes covers anyway. Not what that leaves out (hidden folders),
    /// nor what's inside a No, and a remembered one only for another remembered one
    fn tidy(&mut self, plugin: &str, kind: Kind) {
        let (mut kept, mut now) = self.answers(plugin, kind);
        let spare = |kept: &Answers, now: &Answers, key: &str| {
            // (the folder itself, and what's in it)
            [key.trim_end_matches('/').to_string(), format!("{key}x")]
                .into_iter()
                .take(if key.ends_with('/') { 2 } else { 1 })
                .all(|t| matches!(Trust::closest(kept, now, &Want::Site(t)), Some((Decision::Trusted, _))))
        };
        let folders = |a: &Answers| a.scoped.iter().filter(|(k, d)| k.starts_with('/') && k.len() > 1 && **d == Decision::Trusted).map(|(k, _)| k.clone()).collect::<Vec<_>>();
        for key in folders(&kept) {
            kept.scoped.remove(&key);
            if !spare(&kept, &Answers::default(), &key) {
                kept.scoped.insert(key, Decision::Trusted);
            }
        }
        for key in folders(&now) {
            now.scoped.remove(&key);
            if !spare(&kept, &now, &key) {
                now.scoped.insert(key, Decision::Trusted);
            }
        }
        for (m, a) in [(&mut self.remembered, kept), (&mut self.session, now)] {
            if let Some(old) = m.get_mut(plugin).and_then(|t| t.kinds.get_mut(&kind)) {
                *old = a;
            }
        }
    }

    /// the user said No to this kind often enough
    fn tired(&self, plugin: &str, kind: Kind) -> bool {
        self.noes.get(&(plugin.to_string(), kind)).is_some_and(|n| *n >= ENOUGH)
    }

    fn save(&self) -> Result<(), String> {
        let tmp = self.path.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::create_dir_all(self.path.parent().unwrap())
            .and_then(|_| std::fs::write(&tmp, text(&self.remembered)))
            .and_then(|_| std::fs::rename(&tmp, &self.path))
            .map_err(|e| format!("couldn't save {}: {e}", self.path.display()))
    }
}

/// the buttons for these scopes of a kind: for just these, and for any
fn buttons(kind: Kind, scopes: &[Scope]) -> (&'static str, Option<&'static str>) {
    let this = match scopes {
        [Scope::Anything | Scope::Device(_)] | [] => return ("Yes", None),
        [Scope::Site(s)] if s.starts_with("*.") => "These Sites",
        [Scope::Site(_)] => "This Site",
        [Scope::Links(_)] => "These Links",
        [Scope::File(_)] if kind == Kind::Programs => "This Program",
        [Scope::File(_)] => "This File",
        [Scope::Folder(_) | Scope::Bare(_)] => "This Folder",
        _ if kind == Kind::Network => "These Sites",
        _ => "These Folders",
    };
    (this, Some(kind.any()))
}

/// what the prompt says a plugin wants, and of what: what the first button covers, not only what it's about to use
fn request(kind: Kind, what: &str, target: &str, scope: &Scope) -> (String, String) {
    match scope {
        Scope::Anything => (what.into(), target.into()),
        Scope::Device(_) => (kind.wants().into(), target.into()),
        Scope::File(p) | Scope::Bare(p) if kind == Kind::WriteFiles => ("change".into(), p.clone()),
        Scope::Site(p) | Scope::Links(p) | Scope::Folder(p) | Scope::File(p) | Scope::Bare(p) => (kind.wants().into(), p.clone()),
    }
}

impl State {
    /// what's decided for something a plugin wants, without asking: true allowed, false refused, None would ask.
    /// Changes nothing
    pub fn decided(&self, plugin: usize, kind: Kind, want: &Want) -> Option<bool> {
        if !self.plugins[plugin].declared.allows(kind, want) {
            return Some(false);
        }
        let name = &self.plugins[plugin].name;
        match self.trust.decision(name, kind, want) {
            Some((d, _)) => Some(d == Decision::Trusted),
            None => self.trust.tired(name, kind).then_some(false),
        }
    }

    /// whether a plugin may use a kind everywhere, without a single exception (files always have some: `scope::closed`)
    pub fn everywhere(&self, plugin: usize, kind: Kind) -> bool {
        self.decided(plugin, kind, &Want::Anything) == Some(true) && self.trust.denied(&self.plugins[plugin].name, kind).is_empty()
    }

    /// the user gave a plugin a folder in mps's own dialog
    pub fn give(&mut self, name: &str, kind: Kind, folder: Scope) {
        log("mps", "info", &format!("\"{name}\" trusted for {} ({}), picked by the user (remembered)", kind.key(), folder.key()));
        self.trust.record(name, kind, &[folder], Decision::Trusted, true);
    }

    /// `decided` for paths, as it is now, for another thread
    pub fn answers_for(&self, plugin: usize, kind: Kind) -> impl Fn(&Want) -> Option<bool> + Send + 'static {
        let (kept, now) = self.trust.answers(&self.plugins[plugin].name, kind);
        let declared = self.plugins[plugin].declared.clone();
        move |want| if declared.allows(kind, want) { Trust::closest(&kept, &now, want).map(|(d, _)| d == Decision::Trusted) } else { Some(false) }
    }

    /// folders and files the user said No to, by their keys (`scope::covers`)
    pub fn denied(&self, plugin: usize, kind: Kind) -> Vec<String> {
        self.trust.denied(&self.plugins[plugin].name, kind)
    }

    /// whether `plugin` may do something of a kind (what, and to what: "send a web request
    /// to", "example.com"); asks the user when nothing is decided yet
    pub fn permit(&mut self, plugin: usize, kind: Kind, what: &str, target: &str, want: Want) -> Result<(), String> {
        self.permit_all(plugin, kind, what, vec![(target.to_string(), want)])
    }

    /// the same for several at once, in one prompt that lists those not decided yet
    pub fn permit_all(&mut self, plugin: usize, kind: Kind, what: &str, wants: Vec<(String, Want)>) -> Result<(), String> {
        let name = self.plugins[plugin].name.clone();
        let mut no = None;
        let mut open: Vec<(String, Scope)> = vec![];
        for (target, want) in wants {
            if !self.plugins[plugin].declared.allows(kind, &want) {
                let site = if self.plugins[plugin].declared.has(kind) { format!(" for {target}") } else { String::new() };
                let why = format!("not allowed: [permissions] in its plugin.toml doesn't have {}{site}", kind.key());
                if self.trust.undeclared.insert((plugin, kind)) {
                    log(&name, "error", &why);
                }
                no.get_or_insert(why);
                continue;
            }
            match self.trust.decision(&name, kind, &want) {
                Some((Decision::Trusted, _)) => {}
                Some((Decision::Denied, remembered)) => {
                    no.get_or_insert(refused(&name, kind, &target, remembered));
                }
                None => {
                    let scope = want.scope();
                    if !open.iter().any(|(_, s)| *s == scope) {
                        open.push((target, scope));
                    }
                }
            }
        }
        if !open.is_empty() {
            let asked = self.ask(plugin, &name, kind, what, open);
            no = no.or(asked.err());
        }
        no.map_or(Ok(()), Err)
    }

    fn ask(&mut self, plugin: usize, name: &str, kind: Kind, what: &str, open: Vec<(String, Scope)>) -> Result<(), String> {
        if self.trust.tired(name, kind) {
            return Err(format!("not allowed: you refused \"{name}\" this permission ({}) {ENOUGH} times this session", kind.key()));
        }
        if !self.plugins[plugin].alive {
            return Err("not allowed: the plugin is stopped".into());
        }
        let (targets, scopes): (Vec<String>, Vec<Scope>) = open.into_iter().unzip();
        let (yes, any) = buttons(kind, &scopes);
        let (action, asked) = match kind.whole() {
            Some(all) => (all.to_string(), vec![]),
            None => {
                let (mut does, of): (Vec<String>, Vec<String>) = targets.iter().zip(&scopes).map(|(t, s)| request(kind, what, t, s)).unzip();
                (does.swap_remove(0), of)
            }
        };
        let req = Request {
            parent: self.window_handle.clone(),
            title: "Permission Request - mps".into(),
            plugin: name.to_string(),
            action,
            targets: asked,
            question: "Trust this plugin?".into(),
            remember: "Remember".into(),
            yes: yes.into(),
            any: any.map(Into::into),
            no: "No".into(),
        };

        // everything stops while the user decides
        let was_paused = matches!(self.mpv.get("pause"), Ok(PVal::Bool(true)));
        if !was_paused {
            let _ = self.mpv.set("pause", &PVal::Bool(true));
        }
        INPUT_BLOCKED.store(true, Ordering::SeqCst);
        self.held = None;
        let target = targets.join("\", \"");
        log("mps", "info", &format!("asking whether to trust \"{name}\" ({}): {what} \"{target}\"", kind.key()));
        let answer = crate::host::plugins::watchdog::waiting(|| prompt::ask(&req));
        INPUT_BLOCKED.store(false, Ordering::SeqCst);
        self.prompted = true;
        if !was_paused {
            let _ = self.mpv.set("pause", &PVal::Bool(false));
        }

        let (d, scopes, remember) = match answer {
            Answer::Yes { any: true, remember } => (Decision::Trusted, vec![Scope::Anything], remember),
            Answer::Yes { any: false, remember } => (Decision::Trusted, scopes, remember),
            Answer::No { remember } => (Decision::Denied, scopes, remember),
            Answer::Unavailable(why) => {
                log("mps", "error", &format!("couldn't show the permission prompt, so \"{name}\" was refused ({why})"));
                return Err("not allowed: the permission prompt couldn't be shown".into());
            }
        };
        let keys: Vec<String> = scopes.iter().map(Scope::key).collect();
        log("mps", "info", &format!("\"{name}\" {} for {} ({}) {}", d.word(), kind.key(), keys.join(", "), if remember { "(remembered)" } else { "this session" }));
        self.trust.record(name, kind, &scopes, d, remember);
        match d {
            Decision::Trusted => Ok(()),
            Decision::Denied => Err(refused(name, kind, &target, remember)),
        }
    }
}

fn refused(plugin: &str, kind: Kind, target: &str, remembered: bool) -> String {
    let to = if kind.scoped() { format!(" for {target}") } else { String::new() };
    format!("not allowed: you refused \"{plugin}\" permission ({}){to}{}", kind.key(), if remembered { ", remembered in trust.toml" } else { " this session" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(s: &str) -> Want {
        Want::Site(s.into())
    }
    fn path(s: &str) -> Want {
        Want::Path(s.into())
    }
    fn trust(text: &str) -> Trust {
        Trust { path: PathBuf::new(), remembered: parse(text).0, session: BTreeMap::new(), noes: BTreeMap::new(), undeclared: BTreeSet::new() }
    }

    #[test]
    fn answers_per_site() {
        let given = "[plugins.binge]\nread_files = \"trusted\"\n\n[plugins.binge.network]\n\"*\" = \"denied\"\n\"api.tvmaze.com\" = \"trusted\"\n";
        let (t, said) = parse(given);
        assert!(said.is_empty(), "{said:?}");
        // written back, it reads the same
        assert_eq!(parse(&text(&t)).0, t);
        let tr = trust(given);
        let d = |k, w: Want| tr.decision("binge", k, &w).map(|d| d.0);
        assert_eq!(d(Kind::Network, site("api.tvmaze.com")), Some(Decision::Trusted));
        assert_eq!(d(Kind::Network, site("tvmaze.com")), Some(Decision::Denied));
        assert_eq!(d(Kind::Network, Want::Device("localhost".into())), Some(Decision::Denied));
        assert_eq!(d(Kind::ReadFiles, path("/x/y")), Some(Decision::Trusted));
        assert_eq!(d(Kind::Settings, Want::Anything), None);
        assert_eq!(d(Kind::Streams, Want::Anything), None);
    }

    #[test]
    fn taking_answers_back() {
        let dir = std::env::temp_dir().join(format!("mps-forget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("trust.toml");
        std::fs::write(&file, "[plugins.a]\nmpv = \"trusted\"\n[plugins.a.read_files]\n\"/s/\" = \"trusted\"\n\"/s/private/\" = \"denied\"\n\"/t/\" = \"denied\"\n[plugins.a.network]\n\"*\" = \"trusted\"\n\"10.0.0.2\" = \"denied\"\n\"x.org\" = \"denied\"\n").unwrap();
        let mut t = Trust::load(&dir);
        t.record("a", Kind::ReadFiles, &[Scope::Folder("/u".into())], Decision::Trusted, false);
        t.record("b", Kind::Clipboard, &[Scope::Anything], Decision::Denied, false);
        assert_eq!((t.list(None).len(), t.list(Some("a")).len(), t.list(Some("c")).len()), (9, 8, 0));
        assert!(t.list(Some("a")).contains(&Given { plugin: "a".into(), kind: Kind::ReadFiles, target: "/u/".into(), allowed: true, remembered: false }));
        // a No in a wider Yes stays until that's taken back
        assert!(t.forget("a", Kind::ReadFiles, "/s/private/").is_err() && t.forget("a", Kind::Network, "x.org").is_err());
        assert_eq!(t.decision("a", Kind::ReadFiles, &path("/s/private/x")).map(|d| d.0), Some(Decision::Denied));
        // (any website is no device)
        assert_eq!(t.forget("a", Kind::Network, "10.0.0.2"), Ok(true));
        assert_eq!(t.decision("a", Kind::Network, &Want::Device("10.0.0.2".into())), None);
        assert_eq!((t.forget("a", Kind::ReadFiles, "/s/"), t.forget("a", Kind::ReadFiles, "/s/private/")), (Ok(true), Ok(true)));
        assert_eq!((t.forget("a", Kind::ReadFiles, "/u/"), t.forget("a", Kind::ReadFiles, "/u/")), (Ok(true), Ok(false)));
        assert_eq!((t.forget("a", Kind::Mpv, "*"), t.forget("a", Kind::ReadFiles, "/t/")), (Ok(true), Ok(true)));
        assert!(t.decision("a", Kind::ReadFiles, &path("/s/x")).is_none() && t.decision("a", Kind::Mpv, &Want::Anything).is_none());
        assert_eq!(Trust::load(&dir).list(None).len(), 2);
        // refused three times, taken back: asked again
        for _ in 0..ENOUGH {
            t.record("b", Kind::Clipboard, &[Scope::Anything], Decision::Denied, false);
        }
        assert!(t.tired("b", Kind::Clipboard));
        assert_eq!(t.forget("b", Kind::Clipboard, "*"), Ok(true));
        assert!(!t.tired("b", Kind::Clipboard));
        // nor can a No for one site under a Yes for all of them
        t.record("c", Kind::Network, &[Scope::Site("*.b.org".into())], Decision::Trusted, false);
        t.record("c", Kind::Network, &[Scope::Site("x.b.org".into())], Decision::Denied, false);
        assert!(t.forget("c", Kind::Network, "x.b.org").is_err());
        // a file with a mistake in it isn't written over
        std::fs::write(&file, "[plugins.a\n").unwrap();
        assert!(t.forget("a", Kind::Network, "*").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[plugins.a\n");
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn any_website_is_no_device() {
        let tr = trust("[plugins.a.network]\n\"*\" = \"trusted\"\n\"10.0.0.2\" = \"trusted\"\n");
        assert!(tr.decision("a", Kind::Network, &site("example.com")).is_some());
        assert_eq!(tr.decision("a", Kind::Network, &Want::Device("10.0.0.1".into())), None);
        assert!(tr.decision("a", Kind::Network, &Want::Device("10.0.0.2".into())).is_some());
    }

    #[test]
    fn hidden_folders_ask() {
        let tr = trust("[plugins.a.read_files]\n\"*\" = \"trusted\"\n\"/d/\" = \"trusted\"\n\"/h/.config/mpv/\" = \"trusted\"\n[plugins.b]\nread_files = \"denied\"\n");
        let d = |w: &str, p: &str| tr.decision(w, Kind::ReadFiles, &path(p)).map(|d| d.0);
        assert_eq!((d("a", "/h/Videos/x"), d("a", "/d/x"), d("a", "/h/.config/mpv/mpv.conf")), (Some(Decision::Trusted), Some(Decision::Trusted), Some(Decision::Trusted)));
        assert_eq!((d("a", "/h/.config/vlc/x"), d("a", "/d/x/.git/config"), d("a", "/h/.config")), (None, None, None));
        assert_eq!(d("b", "/h/.config/x"), Some(Decision::Denied));
    }

    #[test]
    fn the_closest_folder_counts() {
        let mut tr = trust("[plugins.a.read_files]\n\"/s/\" = \"trusted\"\n\"/s/private/\" = \"denied\"\n\"/s/private/ok\" = \"trusted\"\n");
        let d = |tr: &Trust, p: &str| tr.decision("a", Kind::ReadFiles, &path(p)).map(|d| d.0);
        assert_eq!(d(&tr, "/s/a/b"), Some(Decision::Trusted));
        assert_eq!(d(&tr, "/s"), Some(Decision::Trusted));
        assert_eq!(d(&tr, "/s/private"), Some(Decision::Denied));
        assert_eq!(d(&tr, "/s/private/x/y"), Some(Decision::Denied));
        assert_eq!(d(&tr, "/s/private/ok"), Some(Decision::Trusted));
        assert_eq!(d(&tr, "/sx"), None);
        assert_eq!(tr.denied("a", Kind::ReadFiles), ["/s/private/"]);
        assert_eq!(tr.decision("a", Kind::WriteFiles, &path("/s/a")), None);
        assert_eq!(tr.decision("b", Kind::ReadFiles, &path("/s/a")), None);
        // any folder doesn't undo a No
        tr.record("a", Kind::ReadFiles, &[Scope::Anything], Decision::Trusted, false);
        assert_eq!(d(&tr, "/sx"), Some(Decision::Trusted));
        assert_eq!(d(&tr, "/s/private/x"), Some(Decision::Denied));
    }

    #[test]
    fn a_wider_yes_takes_the_place_of_those_in_it() {
        let folder = |p: &str| Scope::Folder(p.into());
        let keys = |t: &Trust, m: bool| {
            let of = if m { &t.remembered } else { &t.session };
            of["a"].kinds[&Kind::ReadFiles].scoped.keys().cloned().collect::<Vec<_>>()
        };
        let read = Kind::ReadFiles;
        let mut t = trust("");
        for p in ["/v/one", "/v/two", "/v/no/yes", "/v/.git", "/vv", "/w/one"] {
            t.record("a", read, &[folder(p)], Decision::Trusted, false);
        }
        t.record("a", read, &[Scope::File("/v/x.mkv".into())], Decision::Trusted, false);
        t.record("a", read, &[folder("/v/no")], Decision::Denied, false);
        t.record("a", read, &[folder("/v")], Decision::Trusted, false);
        // what's hidden, what's in a No, and the No itself stay
        assert_eq!(keys(&t, false), ["/v/", "/v/.git/", "/v/no/", "/v/no/yes/", "/vv/", "/w/one/"]);
        // one in it, given later, isn't listed either
        t.record("a", read, &[folder("/v/three")], Decision::Trusted, false);
        assert!(!keys(&t, false).contains(&"/v/three/".to_string()));
        // only a folder's own list doesn't stand for what's in it
        t.record("a", read, &[Scope::Bare("/w".into())], Decision::Trusted, false);
        assert!(keys(&t, false).contains(&"/w/one/".to_string()));
        // a remembered one isn't given up for one that ends with the session, but the other way round
        let mut t = trust("[plugins.a.read_files]\n\"/v/one/\" = \"trusted\"\n");
        t.record("a", read, &[folder("/v")], Decision::Trusted, false);
        assert_eq!((keys(&t, true), keys(&t, false)), (vec!["/v/one/".to_string()], vec!["/v/".to_string()]));
        let mut t = trust("[plugins.a.read_files]\n\"/v/\" = \"trusted\"\n");
        t.record("a", read, &[folder("/v/one")], Decision::Trusted, false);
        assert!(keys(&t, false).is_empty());
        // another kind's are its own
        t.record("a", Kind::WriteFiles, &[folder("/v/one")], Decision::Trusted, false);
        assert_eq!(t.session["a"].kinds[&Kind::WriteFiles].scoped.len(), 1);
    }

    #[test]
    fn all_sites_under_one() {
        let t = trust("[plugins.a.network]\n\"*.b.org\" = \"trusted\"\n\"x.b.org\" = \"denied\"\n\"*.0.0.1\" = \"trusted\"\n\"*.no.org\" = \"denied\"\n\"y.no.org\" = \"trusted\"\n");
        let of = |t: &Trust, w: Want| t.decision("a", Kind::Network, &w).map(|(d, _)| d == Decision::Trusted);
        assert_eq!([site("c.b.org"), site("*.b.org"), site("x.b.org"), site("b.org"), site("xb.org")].map(|w| of(&t, w)), [Some(true), Some(true), Some(false), None, None]);
        assert_eq!([site("z.no.org"), site("y.no.org"), site("*.no.org")].map(|w| of(&t, w)), [Some(false), Some(true), Some(false)]);
        // (no device here, whatever its address ends in)
        assert_eq!(of(&t, Want::Device("127.0.0.1".into())), None);
        assert_eq!(buttons(Kind::Network, &[Scope::Site("*.b.org".into())]).0, "These Sites");
    }

    #[test]
    fn three_noes_are_enough() {
        let mut tr = trust("");
        for (i, s) in ["a.org", "b.org", "c.org"].iter().enumerate() {
            assert!(!tr.tired("a", Kind::Network), "{i}");
            tr.record("a", Kind::Network, &[Scope::Site(s.to_string())], Decision::Denied, false);
        }
        assert!(tr.tired("a", Kind::Network) && !tr.tired("a", Kind::ReadFiles) && !tr.tired("b", Kind::Network));
    }

    #[test]
    fn answers_of_two_players_are_kept() {
        let dir = std::env::temp_dir().join(format!("mps-trust-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (mut a, mut b) = (Trust::load(&dir), Trust::load(&dir));
        a.record("x", Kind::Network, &[Scope::Site("a.org".into())], Decision::Trusted, true);
        b.record("x", Kind::Network, &[Scope::Site("b.org".into())], Decision::Denied, true);
        let c = Trust::load(&dir);
        assert!(c.decision("x", Kind::Network, &site("a.org")).is_some() && c.decision("x", Kind::Network, &site("b.org")).is_some());
        // what the user took away doesn't come back
        std::fs::remove_file(dir.join("trust.toml")).unwrap();
        a.record("x", Kind::Network, &[Scope::Site("c.org".into())], Decision::Trusted, true);
        let c = Trust::load(&dir);
        assert!(c.decision("x", Kind::Network, &site("a.org")).is_none() && c.decision("x", Kind::Network, &site("c.org")).is_some());
        // a file with a mistake in it isn't written over
        let broken = "[plugins.x.network]\n\"a.org\" = \"denied\"\n\"b.org = \"trusted\"\n";
        std::fs::write(dir.join("trust.toml"), broken).unwrap();
        a.record("x", Kind::Network, &[Scope::Site("d.org".into())], Decision::Trusted, true);
        assert_eq!(std::fs::read_to_string(dir.join("trust.toml")).unwrap(), broken);
        assert_eq!(a.decision("x", Kind::Network, &site("d.org")), Some((Decision::Trusted, false)));
        std::fs::remove_file(dir.join("trust.toml")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn keys_that_mean_nothing_are_said() {
        let (_, said) = parse("[plugins.a]\nmpv = { \"*\" = \"trusted\" }\n[plugins.a.network]\n\"https://x.org\" = \"trusted\"\n[plugins.a.read_files]\n\"Videos\" = \"trusted\"\n");
        assert_eq!(said.len(), 3, "{said:?}");
    }

    #[test]
    fn plain_answers_stay_plain() {
        let (t, _) = parse("[plugins.\"a b\"]\nsettings = \"trusted\"\nmpv = \"denied\"\n");
        let out = text(&t);
        assert!(out.contains("[plugins.\"a b\"]\nmpv = \"denied\"\nsettings = \"trusted\"\n"), "{out}");
        assert_eq!(parse(&out).0, t);
    }

    #[test]
    fn programs_one_by_one() {
        let run = |p: &str| Want::Program(p.into());
        let (mut one, mut any) = (Answers::default(), Answers::default());
        one.scoped.insert(run("/usr/bin/a").scope().key(), Decision::Trusted);
        assert!(Trust::closest(&one, &Answers::default(), &run("/usr/bin/a")).is_some());
        for w in [run("/usr/bin/ab"), run("/usr/bin"), Want::Anything] {
            assert!(Trust::closest(&one, &Answers::default(), &w).is_none(), "{w:?}");
        }
        // (any is any, also one in a hidden folder; a No for one stays)
        any.any = Some(Decision::Trusted);
        any.scoped.insert("/home/me/.bin/b".into(), Decision::Denied);
        assert!(matches!(Trust::closest(&any, &Answers::default(), &run("/home/me/.bin/a")), Some((Decision::Trusted, _))));
        assert!(matches!(Trust::closest(&any, &Answers::default(), &run("/home/me/.bin/b")), Some((Decision::Denied, _))));
        assert_eq!(buttons(Kind::Programs, &[run("/usr/bin/a").scope()]), ("This Program", Some("Any Program")));
        assert_eq!(buttons(Kind::Programs, &[Scope::Anything]), ("Yes", None));
    }
}
